import { afterEach, expect, test } from "bun:test";
import {
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  archiveName,
  listedDigest,
  MANAGER_ASSET,
  PUBLISHED_RELEASES,
  previousPrerelease,
} from "../scripts/check-prerelease-upgrade.ts";
import { selectionTarget } from "../scripts/install-prerelease.ts";
import {
  Channel,
  REVIEWED_PREDECESSORS,
} from "../scripts/installer/channel.ts";
import { digest, hash, jsonBytes } from "../scripts/installer/integrity.ts";
import {
  candidateProcesses,
  candidateProcessSummary,
} from "../src/lib/candidate-processes.ts";
// The next.17 manager as it shipped (see the fixture's README).
import { Channel as Next17Channel } from "./fixtures/prerelease-manager-next17/channel.ts";

// HACK-2262: a channel installed by 5.0.0-next.17 could not upgrade to next.18.
// The retained next.17 manager validates every archive member against its own
// allowlist, and next.18's archive adds `hack-lifecycle-supervisor`.

const fixtureTest = (name: string, run: () => void | Promise<void>) =>
  test(name, run, 30_000);
const roots: string[] = [];
afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true });
  }
});
function scratch() {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "hack-mgr-upgrade-")));
  roots.push(root);
  return root;
}
const revision = "a".repeat(40);
const hooks = { signatures: () => {}, quiescence: () => {} };

/** A bundle archive of `version` with the core files plus `extra` members. */
function archive(
  root: string,
  version: string,
  extra: Record<string, string> = {}
) {
  const bundle = join(root, `bundle-${version}-${Object.keys(extra).length}`);
  mkdirSync(bundle, { mode: 0o700 });
  const files: Record<string, Uint8Array> = {
    "hack-native": Buffer.from("fixture-native"),
    "hack-relay-guest": Buffer.from("fixture-guest"),
    "hack-cli": Buffer.from("fixture-cli"),
    "hack-v5": Buffer.from("fixture-launcher"),
    "provider-pins.json": Buffer.from("{}\n"),
    "README.md": Buffer.from("fixture\n"),
    "prerelease.json": jsonBytes({
      schema: "hack.prerelease/v1",
      version,
      tag: `v${version}`,
      source_revision: revision,
      platform: "darwin-arm64",
    }),
    ...Object.fromEntries(
      Object.entries(extra).map(([name, text]) => [name, Buffer.from(text)])
    ),
  };
  files.SHA256SUMS = Buffer.from(
    Object.entries(files)
      .map(([name, bytes]) => `${hash(bytes)}  ${name}\n`)
      .join("")
  );
  for (const [name, bytes] of Object.entries(files)) {
    writeFileSync(join(bundle, name), bytes, {
      mode: name.startsWith("hack-") ? 0o755 : 0o600,
    });
  }
  const path = join(root, `${version}-${Object.keys(extra).length}.tar.gz`);
  const tar = Bun.spawnSync(
    [
      "/usr/bin/tar",
      "--format=ustar",
      "-czf",
      path,
      "-C",
      bundle,
      ...Object.keys(files),
    ],
    { env: { ...process.env, COPYFILE_DISABLE: "1" }, timeout: 10_000 }
  );
  expect(tar.exitCode).toBe(0);
  return { archive: path, checksum: digest(path) };
}
const next18Payload = { "hack-lifecycle-supervisor": "#!/bin/sh\nexit 0\n" };

for (const command of [
  "status",
  "uninstall",
  "select",
  "rollback",
  "stable",
  "install",
  "upgrade",
  "upgrade-manager",
]) {
  fixtureTest(
    `a foreign ${command} leaves the predecessor channel usable`,
    async () => {
      const root = scratch();
      const source = join(root, "old-manager");
      const freshSource = join(root, "new-manager");
      writeFileSync(source, "predecessor", { mode: 0o700 });
      writeFileSync(freshSource, "replacement", { mode: 0o700 });
      const old = new Next17Channel(join(root, "channel"), source, hooks);
      old.initialize();
      const before = readdirSync(old.root).sort();
      const fresh = new Channel(old.root, freshSource, hooks, undefined, {
        command,
      });
      const release = fresh.lock(false, command === "upgrade-manager");
      try {
        if (command === "install" || command === "upgrade") {
          const input = archive(root, "5.0.0-next.18", next18Payload);
          await expect(
            fresh.install(
              "5.0.0-next.18",
              input.archive,
              input.checksum,
              command === "upgrade"
            )
          ).rejects.toThrow("upgrade-manager");
        } else if (command === "upgrade-manager") {
          expect(() => fresh.upgradeManager()).toThrow("reviewed predecessors");
        }
      } finally {
        release();
      }
      expect(readdirSync(old.root).sort()).toEqual(before);
      expect(() => old.validate()).not.toThrow();
    }
  );
}

for (const writer of [true, false]) {
  fixtureTest(
    `${writer ? "launch" : "installer"} waits for a transient selection snapshot`,
    async () => {
      const root = scratch();
      const source = join(root, "manager");
      writeFileSync(source, "manager", { mode: 0o700 });
      const channel = new Channel(
        join(root, "channel"),
        source,
        hooks,
        undefined,
        { command: writer ? "install" : "run" }
      );
      channel.initialize();
      const release = channel.lock(!writer);
      const child = Bun.spawn(
        [
          process.execPath,
          join(import.meta.dir, "fixtures/candidate-launch-worker.ts"),
          channel.root,
          source,
          writer ? "--snapshot" : "--publication",
        ],
        { stdout: "pipe", stderr: "pipe", stdin: "ignore", timeout: 10_000 }
      );
      try {
        const reader = child.stdout.getReader();
        expect(new TextDecoder().decode((await reader.read()).value)).toContain(
          "attempting"
        );
        reader.releaseLock();
        await Bun.sleep(150);
        expect(child.exitCode).toBeNull();
      } finally {
        release();
      }
      const output = child.stdout.getReader();
      expect(new TextDecoder().decode((await output.read()).value)).toContain(
        "acquired"
      );
      output.releaseLock();
      expect(await child.exited).toBe(0);
    }
  );
}

fixtureTest(
  "failed install waits for snapshot readers before removing its stage",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    const input = archive(root, "5.0.0-next.2");
    const child = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "fixtures/candidate-launch-worker.ts"),
        channel.root,
        source,
        "--failing-install",
        input.archive,
        input.checksum,
      ],
      { stdin: "pipe", stdout: "pipe", stderr: "pipe", timeout: 10_000 }
    );
    let release: (() => void) | undefined;
    try {
      const reader = child.stdout.getReader();
      expect(new TextDecoder().decode((await reader.read()).value)).toContain(
        "verifying"
      );
      reader.releaseLock();
      release = new Channel(channel.root, source, hooks).lock(true);
      child.stdin.write("x");
      child.stdin.end();
      await Bun.sleep(150);
      expect(child.exitCode).toBeNull();
      expect(
        readdirSync(channel.root).filter((name) => name.startsWith(".stage-"))
      ).toHaveLength(1);
    } finally {
      release?.();
      child.stdin.end();
      await child.exited;
    }
    const output = child.stdout.getReader();
    expect(new TextDecoder().decode((await output.read()).value)).toContain(
      "cleaned"
    );
    output.releaseLock();
    expect(child.exitCode).toBe(0);
    expect(
      readdirSync(channel.root).filter((name) => name.startsWith(".stage-"))
    ).toHaveLength(0);
  }
);

fixtureTest(
  "installed-forward upgrade preserves the existing refusal to switch independent native homes",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    for (const version of ["5.0.0-next.1", "5.0.0-next.2"]) {
      channel.select(null);
      const input = archive(root, version);
      await channel.install(version, input.archive, input.checksum);
      channel.select(version);
    }
    channel.select("5.0.0-next.1");
    const home = channel.nativeHome("5.0.0-next.1");
    await expect(
      channel.install("5.0.0-next.2", undefined, undefined, true)
    ).rejects.toThrow("select");
    expect(channel.state.selected).toBe("5.0.0-next.1");
    const selected = channel.state.selected;
    if (selected === null) {
      throw new Error("Upgrade deselected the existing candidate.");
    }
    expect(channel.nativeHome(selected)).toBe(home);
  }
);

fixtureTest(
  "a reviewed manager replacement preserves an active predecessor lease without runtime inspection",
  async () => {
    const root = scratch();
    const source = join(root, "manager-before");
    const target = join(root, "manager-after");
    writeFileSync(source, "old manager bytes", { mode: 0o700 });
    writeFileSync(target, "new manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    const input = archive(root, "5.0.0-next.1");
    await channel.install("5.0.0-next.1", input.archive, input.checksum);
    const child = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "fixtures/candidate-launch-worker.ts"),
        channel.root,
        source,
        "--legacy-lease",
      ],
      { stdin: "pipe", stdout: "pipe", stderr: "pipe", timeout: 20_000 }
    );
    try {
      const reader = child.stdout.getReader();
      expect(new TextDecoder().decode((await reader.read()).value)).toContain(
        "legacy lease ready"
      );
      reader.releaseLock();
      const replacement = new Channel(
        channel.root,
        target,
        {
          signatures: () => {},
          predecessors: [digest(source)],
          quiescence: () => {
            throw new Error("Replacement must not inspect or stop the runtime");
          },
        },
        undefined,
        { command: "upgrade-manager" }
      );
      const release = replacement.lock(false, true);
      try {
        replacement.upgradeManager();
      } finally {
        release();
      }
      expect(digest(join(channel.root, "manager"))).toBe(digest(target));
      expect(replacement.state.selected).toBe("5.0.0-next.1");
      expect(child.exitCode).toBeNull();
    } finally {
      child.stdin.end();
      expect(await child.exited).toBe(0);
    }
  }
);

for (const backend of ["compose", "native"]) {
  fixtureTest(
    `install retains selection with ${backend} MCP, host exec and legacy leases; upgrade pins new launches`,
    async () => {
      const root = scratch();
      const source = join(root, "manager");
      writeFileSync(source, "manager bytes", { mode: 0o700 });
      let probeDuringExtraction = false;
      const open = (command: string, interrupt = false) =>
        new Channel(
          join(root, "channel"),
          source,
          {
            checkpoint: (point) => {
              if (interrupt && point === "version-published") {
                throw new Error("interrupted before selection");
              }
            },
            signatures: () => {
              if (probeDuringExtraction) {
                const result = Bun.spawnSync(
                  [
                    process.execPath,
                    join(
                      import.meta.dir,
                      "fixtures/candidate-launch-worker.ts"
                    ),
                    join(root, "channel"),
                    source,
                    "--version",
                  ],
                  {
                    env: { ...process.env, HACK_RUNTIME_BACKEND: backend },
                    timeout: 5000,
                  }
                );
                expect(result.stderr.toString()).toBe("");
                expect(result.exitCode).toBe(0);
                expect(result.stdout.toString()).toContain("5.0.0-next.1:");
              }
            },
            quiescence: () => {
              throw new Error(
                "Online publication must not stop or inspect the runtime"
              );
            },
          },
          undefined,
          { command }
        );
      const first = open("install");
      first.initialize();
      first.validate();
      const payload = (version: string) =>
        archive(root, version, {
          "hack-cli": `#!/bin/sh\nprintf '${version}:%s:%s\\n' "$1" "$2"\ncase "$1" in mcp|host) read -r done ;; esac\n`,
          "hack-v5": '#!/bin/sh\nexec "$(dirname "$0")/hack-cli" "$@"\n',
        });
      const a = payload("5.0.0-next.1");
      const b = payload("5.0.0-next.2");
      await first.install("5.0.0-next.1", a.archive, a.checksum);
      const launch = (args: string[]) =>
        Bun.spawn(
          [
            process.execPath,
            join(import.meta.dir, "fixtures/candidate-launch-worker.ts"),
            first.root,
            source,
            ...args,
          ],
          {
            env: { ...process.env, HACK_RUNTIME_BACKEND: backend },
            stdin: "pipe",
            stdout: "pipe",
            stderr: "pipe",
            timeout: 25_000,
          }
        );
      const running = [
        launch(["mcp", "serve"]),
        launch(["host", "exec"]),
        launch(["--legacy-lease"]),
      ];
      try {
        for (const [index, child] of running.entries()) {
          const reader = child.stdout.getReader();
          const ready = await reader.read();
          expect(new TextDecoder().decode(ready.value)).toContain(
            index === 2 ? "legacy lease ready" : "5.0.0-next.1:"
          );
          reader.releaseLock();
        }
        const installer = open("install");
        const releaseInstall = installer.lock();
        try {
          expect(() => open("upgrade").lock()).toThrow(
            "Another candidate manager"
          );
          probeDuringExtraction = true;
          await installer.install("5.0.0-next.2", b.archive, b.checksum);
          probeDuringExtraction = false;
          expect(installer.state.selected).toBe("5.0.0-next.1");
          expect(Object.keys(installer.state.installed)).toContain(
            "5.0.0-next.2"
          );
        } finally {
          releaseInstall();
        }
        const upgrader = open("upgrade");
        const releaseUpgrade = upgrader.lock();
        try {
          await upgrader.install("5.0.0-next.2", undefined, undefined, true);
        } finally {
          releaseUpgrade();
        }
        expect(upgrader.state.selected).toBe("5.0.0-next.2");
        expect(upgrader.state.previous).toBe("5.0.0-next.1");
        const observed = await candidateProcesses({
          root: first.root,
          installed: Object.keys(upgrader.state.installed),
          selected: upgrader.state.selected,
        });
        expect(observed.complete).toBe(true);
        expect(
          observed.running.filter((item) => item.version === "5.0.0-next.1")
        ).toHaveLength(2);
        expect(candidateProcessSummary(observed)).toContain(
          "2 processes still on 5.0.0-next.1"
        );
        const destructive = open("uninstall");
        expect(() => destructive.lock()).toThrow("launcher is active");
        for (const child of running) {
          expect(child.exitCode).toBeNull();
        }
        const fresh = launch(["--version"]);
        expect(await new Response(fresh.stdout).text()).toContain(
          "5.0.0-next.2:"
        );
        expect(await fresh.exited).toBe(0);
        // Lose the selection write while predecessor leases are still live.
        // A new writer must reclaim a dead writer's stage, not its version.
        const target = "5.0.0-next.3";
        const c = payload(target);
        const interrupted = open("upgrade", true);
        const releaseInterrupted = interrupted.lock();
        try {
          await expect(
            interrupted.install(target, c.archive, c.checksum, true)
          ).rejects.toThrow("interrupted before selection");
        } finally {
          releaseInterrupted();
        }
        const inodes = () =>
          [".manager.lock", "bin", "versions", `versions/${target}`].map(
            (name) => statSync(join(first.root, name)).ino
          );
        const before = inodes();
        const stale = join(first.root, `.stage-${"a".repeat(32)}`);
        mkdirSync(stale, { mode: 0o700 });
        writeFileSync(join(stale, "partial"), "interrupted download");
        const retry = open("upgrade");
        const releaseRetry = retry.lock();
        try {
          expect(retry.state.selected).toBe("5.0.0-next.2");
          expect(retry.state.installed[target]).toBeUndefined();
          await retry.install(target, c.archive, c.checksum, true);
          retry.validate();
          expect(retry.state.selected).toBe(target);
          expect(retry.state.previous).toBe("5.0.0-next.2");
          expect(retry.nativeHome(target)).toBe(
            first.nativeHome("5.0.0-next.1")
          );
          expect(inodes()).toEqual(before);
          expect(
            readdirSync(first.root).filter((name) => name.startsWith(".stage-"))
          ).toEqual([]);
          expect(running.every((child) => child.exitCode === null)).toBe(true);
        } finally {
          releaseRetry();
        }
        for (const child of running) {
          child.stdin.write("done\n");
          child.stdin.end();
          expect(await child.exited).toBe(0);
        }
      } finally {
        for (const child of running) {
          child.stdin.end();
          if (child.exitCode === null) {
            child.kill();
          }
          await child.exited;
        }
      }
    }
  );
}

fixtureTest(
  "install beside a selected candidate never requires upgrade or quiescence",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    channel.validate();
    const a = archive(root, "5.0.0-next.1");
    const b = archive(root, "5.0.0-next.2");
    await channel.install("5.0.0-next.1", a.archive, a.checksum);
    const installer = new Channel(
      channel.root,
      source,
      {
        signatures: () => {},
        quiescence: () => {
          throw new Error("runtime is active");
        },
      },
      undefined,
      { command: "install" }
    );
    const release = installer.lock();
    try {
      await installer.install("5.0.0-next.2", b.archive, b.checksum);
      expect(installer.state.selected).toBe("5.0.0-next.1");
      expect(installer.state.previous).toBeNull();
    } finally {
      release();
    }
  }
);

fixtureTest(
  "a next.17 channel refuses the next.18 bundle, and the next manager's upgrade-manager takes it over",
  async () => {
    const root = scratch();
    const channelRoot = join(root, "channel");
    // The retained manager is a byte copy of the installer that created the
    // channel; its bytes stand for the released next.17 manager.
    const next17Source = join(root, "hack-next-manager-next17");
    writeFileSync(next17Source, "next.17 manager bytes", { mode: 0o700 });
    const next17 = new Next17Channel(channelRoot, next17Source, hooks);
    next17.initialize();
    const a17 = archive(root, "5.0.0-next.17");
    await next17.install("5.0.0-next.17", a17.archive, a17.checksum);
    const a18 = archive(root, "5.0.0-next.18", next18Payload);

    // The refusal the Mac saw, from the manager that shipped.
    await expect(
      next17.install("5.0.0-next.18", a18.archive, a18.checksum, true)
    ).rejects.toThrow("Foreign, duplicate or traversing archive entry.");
    expect(next17.state.selected).toBe("5.0.0-next.17");

    // The next release's standalone manager cannot install into a channel that
    // another manager owns, and says how to take it over.
    const nextSource = join(root, "hack-next-manager-next");
    writeFileSync(nextSource, "next manager bytes", { mode: 0o700 });
    const fresh = new Channel(channelRoot, nextSource, hooks);
    fresh.validate();
    // A device-only marker has no evidence of the original volume after
    // renumbering. Even a readable UUID cannot replace its missing pin.
    const marker = join(channelRoot, ".channel.json");
    const original = digest(marker);
    const moved = new Channel(channelRoot, nextSource, {
      ...hooks,
      device: () => statSync(channelRoot).dev + 1,
      volumeUuid: () => "ab".repeat(16),
    });
    expect(() => moved.initialize()).toThrow("fresh --root");
    expect(() => moved.validate()).toThrow("fresh --root");
    expect(digest(marker)).toBe(original);
    await expect(
      fresh.install("5.0.0-next.18", a18.archive, a18.checksum, true)
    ).rejects.toThrow("upgrade-manager");

    // Only a listed predecessor is replaced: these fixture bytes are not a
    // released manager, so the shipped list refuses them...
    expect(() => fresh.upgradeManager()).toThrow(
      "explicit upgrade supports only reviewed predecessors"
    );
    // ...and the same bytes listed as a predecessor are taken over.
    const next = new Channel(channelRoot, nextSource, {
      ...hooks,
      predecessors: [hash(Buffer.from("next.17 manager bytes"))],
    });
    next.validate();
    next.upgradeManager();
    expect(digest(join(channelRoot, "manager"))).toBe(
      hash(Buffer.from("next manager bytes"))
    );
    // The documented command then upgrades with the new retained manager. The
    // next.17 bundle and its homes are kept for rollback.
    await next.install("5.0.0-next.18", a18.archive, a18.checksum, true);
    expect(next.state.selected).toBe("5.0.0-next.18");
    expect(Object.keys(next.state.installed).sort()).toEqual([
      "5.0.0-next.17",
      "5.0.0-next.18",
    ]);
  }
);

test("the released compiled managers are reviewed predecessors", () => {
  // Each digest is hack-next-manager-darwin-arm64 in that release's
  // INSTALLER-SHA256SUMS.
  expect(REVIEWED_PREDECESSORS).toEqual([
    "ed606f521e36685d33657d91eed171cd612e6e66e3d83bdfa773a3aaeaf4fd71", // next.6-7
    "e6c667aa32bc345b3a58bc487f0c9a4a6e4fb68d2ae9a35f2bbbbf745a5a4f05", // next.8-12
    "3feb7cef0d1eff57ae54d2ee031fca2e769c9610acab3a04079b7b75cee81e3d", // next.13-16
    "85bbe4f064b3277efc88a9f79c197e81950ab8881320aef1b3443b70d95b530f", // next.17
    "90d1bc60bfd2b7eaad48dcf56ad45264f395c0ac1a8c4530e986be7fa194d4d9", // next.18
    "ba47091559a80b2abbb246b8e86c5530b8ddb068973f5136e120d36e2003fae6", // next.19
    "2e9183b4ce7b4c4c5659f9ae33677699e1cdc9f5553e1b668bbbe6ea6846ac7b", // next.20
    "af7d25e2db3e5d0edf8d0e308a49db928f1bc7f138beb54b9d3b0ccae83ee423", // next.21
    "df75f28ef2fdd892e9d17f5528171117488b426a2fe9140ac3dd9add924ae45a", // next.22
    "c9cc02744bf801986f8962699fe633566790cb3a6e7bfff2beb0536107a56b66", // next.23
    // From next.23 on, the Linux managers in that release's SHA256SUMS-linux.
    "e946ba95a49018b0eff8ff81161d1ccf1a086627773e62a30db53e4e94c9195b", // next.23 linux-x86_64
    "be1599a85cd4251df4a9779f2e7fa16480094ebb48ec97ca4e9dad6dd73d0094", // next.23 linux-arm64
    "892c4cdf3a99e309df4b4d406f7e76e2b422b72f4dd2a47bef1f0b36dd29ee27", // next.24
    "00e6e01b05bd6f05ac32a41ab06b7309767d701653b220ede5148c2ffb66388c", // next.24 linux-x86_64
    "f52beab69e5ec62e237da74ae64a0cdef7887bcae51380ca6a0270e4b45e4d27", // next.24 linux-arm64
    "dfba3ea7bfcfbeffd5de38e0d3b0818657912764cd184d949e04deec00edb153", // next.25
    "6219e16a7b2d3eb83eaa440315829c4d77fb20af0f74664d04d8491899ea6404", // next.25 linux-x86_64
    "a07bd7d5cd8cf6c0788c1ab2d9cd29d481850e73065709683d3c2c372182fbc4", // next.25 linux-arm64
    "8467fe1b4ff48074ab1fd8d1ad96dcbc9f72639de9432dae59b1817fa9f97748", // next.26
    "03a03c78db05cfe0e60504e6cdbc27816398fdd310a984fa09058f037c966179", // next.26 linux-x86_64
    "3a4c3eca6e3c6df615342a3e4b39ac2dae2dd74d6b74e001595d87f7d244e4d9", // next.26 linux-arm64
    "a6d93f87e701383de9341fa08aa9df1cce029f8dd44d03cac0e5b68ee6d93152", // next.27
    "22d201e99bb4d31aead14b0685c8853f38fce6167a2f5ea8940da5d44fbbe946", // next.27 linux-x86_64
    "61ec352c6dd8c09830f29bbf53e8acec262e0e0d001d2664fa64ca14cfdcc849", // next.27 linux-arm64
    "90bf732b23d413df314352632b8808cc191e3681543746ce2e81ccbf0ad4d894", // next.28
    "44769f55357ca18dad0374a83fc506f9f72723c42ce5424d2fe30d39ba766901", // next.28 linux-x86_64
    "6f9c44bd3fb8c251aa8dad45105ac97609c37a6ac8ad9e1dadea58713c42c8bc", // next.28 linux-arm64
    "cb5fe2ca7ce491bdd3ade6708ad39dfeea395cd182fb232d9e9d1955b24463e0", // next.29
    "9f1579c35c2f20a6a0e741ebac39e326e0c22f4f38167fa950351b7473c72220", // next.29 linux-x86_64
    "772d719cdcb048f5eb67a6a36151970962cbc2595a357f064a57991fb12099ab", // next.29 linux-arm64
    "cc4d000ef2e4402a2bff0f69161fcd420fe073a5f0a576d9b4f8536af274d548", // next.30
    "06c15d82541b983be868e89e942408c4a0ebb3110d21c4e53bbdea1d902802d0", // next.30 linux-x86_64
    "9a1c16e597fcd80730cee364b6ce07da26ed0a90607583fa9ccdfb5eb2bf4192", // next.30 linux-arm64
    "70545c92287db32a9125f7394d9b74ea2a11c88db9c71c40761887b76f08dd80", // next.32
    "9c48a1921d04dfcaa2f34e89574f94bbacf43dfc10a9630fa3dff2f7e61e36c4", // next.32 linux-x86_64
    "67c27c4474bb4ae33d150decb4034775193edafa69e6b56249607f9c14ab86db", // next.32 linux-arm64
    "7594992d32a757631497b4b6f03e1129a19ede573d67840d6761ccf8298f9c58", // next.34
    "f2ac8989e4ffca8974cf17ee752240057f79e6a085d7ea1a4bfef4595b5686a3", // next.34 linux-x86_64
    "a04ce7cc98266dbac2b4b0599b17a84868d530bd8b89f4a1f97b53c678e50986", // next.34 linux-arm64
    "231153d3e6d27db12d42a1019abdeedff0a981072a571f3b5966e79d51b5f872", // next.35
    "95adb0550a8da554c13b8a676e8ea15718a7bedca7be0f522ce0ab8344770a73", // next.35 linux-x86_64
    "a11036a7742335069e24c0ec0189dc559782902d21ac22d467136efd427a0432", // next.35 linux-arm64
    "8ee9fef8f8df749fae668c2fb23fa04a4d067b29e3cc43777c537bf3ed518439", // next.36
    "00b2b47405beee1d4572c98cdb2b99540c76f1c5bae15ca22585fc6ca5bd6092", // next.36 linux-x86_64
    "45e4cfd1b1d13bf321e14ad0f4a2657faa6d0a5e89b23edddca9aee20dc60c0e", // next.36 linux-arm64
    "82854183ef4fa41ad4c56c563c16bb111a8c20bf9d0cd8fe7237801ec36fe74b", // next.37
    "8f8a6d8403fc502dc8582a176ae1975709fd2bcc2af7055ec1d2a3c1c1f3d8d8", // next.37 linux-x86_64
    "314aa3ba57505f37f0d836246000b2ba8706ef85e1486ced1ed211483b83e67c", // next.37 linux-arm64
    "8b1d0398d5c93152e5920e278b11f367149ef9c0a88eeb6c21f89932a74b8dfb", // next.38
    "c7ee706ece6768f50279ce5737fb75309ad1906a0364fd3071bee6ed0a63827e", // next.38 linux-x86_64
    "fa4add6117cde2369f7d9ec2801c310bc7ceecdca1524c6293578dd00900e4b7", // next.38 linux-arm64
    "2231b071ce6804583ae6e02f6c49ac9b4272d8172610fc529f76eb8d9421686d", // next.39
    "66c9fd9927b6d0ec63215ee608ea3dd64ddd3ea071a7d268f60a63824fc6562c", // next.39 linux-x86_64
    "0baa981fd1c2b554350e6d9abf87e09ac24c91d0c0c2c5d69891a857555e467f", // next.39 linux-arm64
    "5139ff20bc65a72312dc8794ec37d9c33f8757a19104ac2d3733bffb7103c572", // next.40
    "415267f73809e67471ba17b15c901e5a524f71f73624da681ccb3a79dadfc0c5", // next.40 linux-x86_64
    "de86ebf5f644c6c8c4d6115f1cd0961c0fccb5c9476602e182fb1ac3ab2d7e55", // next.40 linux-arm64
    "79658646aeaf5d2dd5a9bb2631c12d9a2c858441ad2992362f4d0d9a242d56da", // next.41
    "eec9e4455f16f41144de0be131569b6803450150b2ba5411a5c15cb387a4c775", // next.41 linux-x86_64
    "a1014c11036248ad5240c6eb45018013052db6eee306ab9c8d72fb7e100b88b6", // next.41 linux-arm64
  ]);
});

fixtureTest(
  "an unknown payload from a newer release is refused with the step that fixes it",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    const future = archive(root, "5.0.0-next.30", {
      "hack-future-tool": "#!/bin/sh\nexit 0\n",
    });
    const refusal = channel.install(
      "5.0.0-next.30",
      future.archive,
      future.checksum
    );
    await expect(refusal).rejects.toThrow("hack-future-tool");
    await expect(refusal).rejects.toThrow("upgrade-manager");
    await expect(refusal).rejects.toThrow("nothing changed");
    expect(channel.state.selected).toBeNull();
    // A name that is not a plain file name keeps the generic refusal and is
    // never echoed back.
    const nested = archive(root, "5.0.0-next.31", {
      ".hidden-payload": "x",
    });
    await expect(
      channel.install("5.0.0-next.31", nested.archive, nested.checksum)
    ).rejects.toThrow("Foreign, duplicate or traversing archive entry.");
  }
);

test("the release gate upgrades from the newest published prerelease before the candidate", () => {
  const tags = [
    "v5.0.0-next.9",
    "v5.0.0-next.17",
    "v5.0.0-next.18",
    "v5.0.0-next.19",
    "v4.9.0",
    "v5.0.0-next.18-rc",
    "not-a-tag",
  ];
  expect(previousPrerelease(tags, "5.0.0-next.19")).toBe("5.0.0-next.18");
  expect(previousPrerelease(tags, "5.0.0-next.18")).toBe("5.0.0-next.17");
  expect(previousPrerelease(tags, "5.1.0-next.1")).toBe("5.0.0-next.19");
  expect(previousPrerelease(["v4.9.0"], "5.0.0-next.1")).toBeNull();
  expect(archiveName("5.0.0-next.18")).toBe(
    "hack-5.0.0-next.18-darwin-arm64-native.tar.gz"
  );
  const sums = `${"a".repeat(64)}  ${MANAGER_ASSET}\n${"b".repeat(64)} *hack-next-install.sh\n`;
  expect(listedDigest(sums, MANAGER_ASSET)).toBe("a".repeat(64));
  expect(listedDigest(sums, "hack-next-install.sh")).toBe("b".repeat(64));
  expect(() => listedDigest(sums, "missing")).toThrow("not listed");
});

test("the gate runs a previous release only from its own reviewed pins", () => {
  // Release assets are mutable: each release's manager and archive are pinned
  // together, so a later reviewed manager cannot stand in for an older one.
  expect(PUBLISHED_RELEASES).toEqual({
    "5.0.0-next.17": {
      manager:
        "85bbe4f064b3277efc88a9f79c197e81950ab8881320aef1b3443b70d95b530f",
      archive:
        "6f63804f5f81935ba9cfa05ab085e1ccbffc789e89633277547b0e85da1e1466",
    },
    "5.0.0-next.18": {
      manager:
        "90d1bc60bfd2b7eaad48dcf56ad45264f395c0ac1a8c4530e986be7fa194d4d9",
      archive:
        "da7c3e74629c049a25c40fbe95c5aa35433f241499065df372a23b27ee95aaee",
    },
    "5.0.0-next.19": {
      manager:
        "ba47091559a80b2abbb246b8e86c5530b8ddb068973f5136e120d36e2003fae6",
      archive:
        "57efde68a6424fc7cf0c710d058735b1e3a50cbac8e2f211b0208572aed33086",
    },
    "5.0.0-next.20": {
      manager:
        "2e9183b4ce7b4c4c5659f9ae33677699e1cdc9f5553e1b668bbbe6ea6846ac7b",
      archive:
        "a20c32bb090f7535e167702f37910812130b45d96d2d5eb930588328a1f31060",
    },
    "5.0.0-next.21": {
      manager:
        "af7d25e2db3e5d0edf8d0e308a49db928f1bc7f138beb54b9d3b0ccae83ee423",
      archive:
        "7e7f887a09d435ee20a4dfd0afe7b33eb5a171660937efd443fac73ecc09ff0e",
    },
    "5.0.0-next.22": {
      manager:
        "df75f28ef2fdd892e9d17f5528171117488b426a2fe9140ac3dd9add924ae45a",
      archive:
        "a0d36c68d0e670a2d9b8dfad895136a17fa6706fc7b84072a962afa6d1994f51",
    },
    "5.0.0-next.23": {
      manager:
        "c9cc02744bf801986f8962699fe633566790cb3a6e7bfff2beb0536107a56b66",
      archive:
        "c17cb20bfe955fb188273701f8e39016cd7e4394ebc6cb7a1714959ff2a842a4",
    },
    "5.0.0-next.24": {
      manager:
        "892c4cdf3a99e309df4b4d406f7e76e2b422b72f4dd2a47bef1f0b36dd29ee27",
      archive:
        "b77eb0908d62db66fda707ec66e2c237ae217ea340b128ebafcb57d0ee60e59d",
    },
    "5.0.0-next.25": {
      manager:
        "dfba3ea7bfcfbeffd5de38e0d3b0818657912764cd184d949e04deec00edb153",
      archive:
        "01f5a7a469a6087c78a1491a9ac82feffb48018a534fa227a8a636e1b8c3aed1",
    },
    "5.0.0-next.26": {
      manager:
        "8467fe1b4ff48074ab1fd8d1ad96dcbc9f72639de9432dae59b1817fa9f97748",
      archive:
        "3146de32ea692882f9be489ce4f6fc2bc264ea7cdc9905ad1388305281e84718",
    },
    "5.0.0-next.27": {
      manager:
        "a6d93f87e701383de9341fa08aa9df1cce029f8dd44d03cac0e5b68ee6d93152",
      archive:
        "2f1ddbbc85b9e356568709fd95de968f3d909254055eb1897cfc40187ba793aa",
    },
    "5.0.0-next.28": {
      manager:
        "90bf732b23d413df314352632b8808cc191e3681543746ce2e81ccbf0ad4d894",
      archive:
        "d85593a034f19043fd3c91894f7b28a91a9116fe2e63c0d3968aa359fc173af9",
    },
    "5.0.0-next.29": {
      manager:
        "cb5fe2ca7ce491bdd3ade6708ad39dfeea395cd182fb232d9e9d1955b24463e0",
      archive:
        "ea85a932a229a3a9d5e735c9edbb6ed22c506b6bee0d81ac01178f704e26f766",
    },
    "5.0.0-next.30": {
      manager:
        "cc4d000ef2e4402a2bff0f69161fcd420fe073a5f0a576d9b4f8536af274d548",
      archive:
        "f45b9f3d78d18a39811f31f3cc8b66f755ef396eacd6b93572aaed0502f1fb34",
    },
    "5.0.0-next.32": {
      manager:
        "70545c92287db32a9125f7394d9b74ea2a11c88db9c71c40761887b76f08dd80",
      archive:
        "530270463a4e74fe35a26861339e795b6a4f7cc8871aa146c21494d2b272f474",
    },
    "5.0.0-next.34": {
      manager:
        "7594992d32a757631497b4b6f03e1129a19ede573d67840d6761ccf8298f9c58",
      archive:
        "e33a435de35800b07806933853499c69c2027e5b81031df0c20d80f70b5c196b",
    },
    "5.0.0-next.35": {
      manager:
        "231153d3e6d27db12d42a1019abdeedff0a981072a571f3b5966e79d51b5f872",
      archive:
        "77fa94d7f3d3b5bf865bebe78c7cf0880834f9aa58e738cc33b3de398c3cd5f2",
    },
    "5.0.0-next.36": {
      manager:
        "8ee9fef8f8df749fae668c2fb23fa04a4d067b29e3cc43777c537bf3ed518439",
      archive:
        "a3955d9868b41dc4d7ddc8a21eebd84634a812c88416d47fc0b4ee5c2ea6aa39",
    },
    "5.0.0-next.37": {
      manager:
        "82854183ef4fa41ad4c56c563c16bb111a8c20bf9d0cd8fe7237801ec36fe74b",
      archive:
        "c4aa227e9f0b84b5d62066792e8cd715657752800e48f82f0a43afba94a4dff5",
    },
    "5.0.0-next.38": {
      manager:
        "8b1d0398d5c93152e5920e278b11f367149ef9c0a88eeb6c21f89932a74b8dfb",
      archive:
        "7d4b0d3ca1761cf347c4e5088a39da77f662013ba3e0802ea9f416d77f050b7f",
    },
    "5.0.0-next.39": {
      manager:
        "2231b071ce6804583ae6e02f6c49ac9b4272d8172610fc529f76eb8d9421686d",
      archive:
        "6b14994a8fd53ad9ed8b92a5873155ca33b31f8d50718375c0cffae3409f6e17",
    },
    "5.0.0-next.40": {
      manager:
        "5139ff20bc65a72312dc8794ec37d9c33f8757a19104ac2d3733bffb7103c572",
      archive:
        "fd902e4c246054aef2b3503d258ce99c7d3f6896cd7f656a9dc81defc86cb2fc",
    },
    "5.0.0-next.41": {
      manager:
        "79658646aeaf5d2dd5a9bb2631c12d9a2c858441ad2992362f4d0d9a242d56da",
      archive:
        "e924cd146bc6c049afe26c232f468eb2b8ee588549e61c8fd378da9ac26183f4",
    },
  });
  for (const { manager } of Object.values(PUBLISHED_RELEASES)) {
    expect(REVIEWED_PREDECESSORS).toContain(manager);
  }
});

fixtureTest(
  "after a rollback, upgrade moves forward to an installed newer version",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    const a17 = archive(root, "5.0.0-next.17");
    const a18 = archive(root, "5.0.0-next.18");
    await channel.install("5.0.0-next.17", a17.archive, a17.checksum);
    await channel.install("5.0.0-next.18", a18.archive, a18.checksum, true);
    channel.select(
      selectionTarget({
        command: "rollback",
        version: undefined,
        state: channel.state,
      })
    );
    expect(channel.state.selected).toBe("5.0.0-next.17");
    await channel.install("5.0.0-next.18", a18.archive, a18.checksum, true);
    channel.select(
      selectionTarget({
        command: "select",
        version: "5.0.0-next.18",
        state: channel.state,
      })
    );
    expect(channel.state.selected).toBe("5.0.0-next.18");
    expect(channel.state.previous).toBe("5.0.0-next.17");
    // An older version that is not installed is still no upgrade.
    const a16 = archive(root, "5.0.0-next.16");
    await expect(
      channel.install("5.0.0-next.16", a16.archive, a16.checksum, true)
    ).rejects.toThrow(
      "Upgrade must increase the prerelease version. To use an installed older version, run: hack-next --manager select --version VERSION"
    );
    expect(channel.state.selected).toBe("5.0.0-next.18");
  }
);

test("select needs an installed --version; rollback without one returns to the previous", () => {
  const state = {
    installed: { "5.0.0-next.17": {}, "5.0.0-next.18": {} },
    previous: "5.0.0-next.17",
  };
  expect(
    selectionTarget({ command: "select", version: "5.0.0-next.18", state })
  ).toBe("5.0.0-next.18");
  expect(() =>
    selectionTarget({ command: "select", version: undefined, state })
  ).toThrow("select requires --version");
  expect(() =>
    selectionTarget({ command: "select", version: "5.0.0-next.19", state })
  ).toThrow("not installed");
  expect(
    selectionTarget({ command: "rollback", version: undefined, state })
  ).toBe("5.0.0-next.17");
  expect(() =>
    selectionTarget({
      command: "rollback",
      version: undefined,
      state: { ...state, previous: null },
    })
  ).toThrow("No retained rollback version.");
});

fixtureTest(
  "a present retained folder or dangling symlink still requires its recorded receipt",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const channel = new Channel(join(root, "channel"), source, hooks);
    channel.initialize();
    const first = "5.0.0-next.16";
    const second = "5.0.0-next.17";
    const a = archive(root, first);
    const b = archive(root, second);
    await channel.install(first, a.archive, a.checksum);
    await channel.install(second, b.archive, b.checksum, true);
    const directory = join(channel.root, "versions", first);
    const receipt = join(directory, ".receipt.json");
    appendFileSync(receipt, "\n");
    expect(() => channel.lock(true)).toThrow("installation receipt changed");
    rmSync(receipt);
    expect(() => channel.lock(true)).toThrow("Incomplete or foreign version");
    rmSync(directory, { recursive: true });
    symlinkSync(join(root, "absent"), directory);
    expect(() => channel.lock(true)).toThrow("Foreign or aliased path");
  }
);

fixtureTest(
  "an interrupted reinstall always leaves the selected version recoverable",
  async () => {
    const root = scratch();
    const source = join(root, "manager");
    writeFileSync(source, "manager bytes", { mode: 0o700 });
    const version = "5.0.0-next.17";
    const bundle = archive(root, version);
    const channelRoot = join(root, "channel");
    const channel = new Channel(channelRoot, source, hooks);
    channel.initialize();
    await channel.install(version, bundle.archive, bundle.checksum);
    rmSync(join(channelRoot, "versions", version), { recursive: true });
    for (const stop of ["sync:.selection.json", "version-published"]) {
      const repair = new Channel(
        channelRoot,
        source,
        {
          ...hooks,
          checkpoint: (point) => {
            if (point === stop) {
              throw new Error("interrupted");
            }
          },
        },
        "darwin-arm64",
        { command: "install", version }
      );
      const unlock = repair.lock();
      try {
        await expect(
          repair.install(version, bundle.archive, bundle.checksum)
        ).rejects.toThrow(
          stop === "version-published"
            ? "interrupted"
            : "Publication durability is uncertain"
        );
      } finally {
        unlock();
      }
    }
    channel.validate();
    expect(channel.state.selected).toBe(version);
    expect(channel.state.installed[version]).toBe(
      digest(join(channelRoot, "versions", version, ".receipt.json"))
    );
  }
);

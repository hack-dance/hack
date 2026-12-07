import { afterAll, afterEach, test as bunTest, expect } from "bun:test";
import { randomBytes } from "node:crypto";
import { appendFile } from "node:fs/promises";
import {
  abandonNativeComposeUnusedSeed,
  type NativeComposeSeedTarget,
  seedNativeComposeCommandStorage,
} from "../src/lib/native-compose-command-storage.ts";
import {
  createNativeComposeFinishCopy,
  type NativeComposeFinishCopyResult,
  removeNativeComposeUnusedSeedVolumes,
} from "../src/lib/native-compose-finish-copy.ts";
import type { NativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { NATIVE_STORAGE_DOCKER_ARTIFACT } from "../src/lib/native-compose-storage-witness-docker-artifact.ts";
import {
  closeSeedFixtures,
  fixture,
  names,
  publish,
} from "./helpers/native-compose-storage-fake-engine.ts";

/**
 * HACK-2905 on a real Docker engine: the real witness carrier enrolls and
 * re-proves each target, and the real copy helper fills it. Opt in with
 * `HACK_TEST_FINISH_COPY_DOCKER=1`; the pinned helper image must already be
 * cached (`docker pull oven/bun@<pinned digest>`), as the product never pulls
 * it. `HACK_TEST_FINISH_COPY_MIB` sizes the random payload (default 1024).
 * `HACK_TEST_FINISH_COPY_REPORT` appends measurements to that file.
 *
 * Only volumes this file creates are touched: the sources carry a per-run
 * label and the targets have this run's fixed native names. All of them are
 * removed after each case.
 */
const test = bunTest.skipIf(process.env.HACK_TEST_FINISH_COPY_DOCKER !== "1");
const run = randomBytes(6).toString("hex");
const LABEL = `io.hack.test.hack2905=${run}`;
const IMAGE = `oven/bun@${NATIVE_STORAGE_DOCKER_ARTIFACT.imageId}`;
const created = new Set<string>();
const MIB = Number(process.env.HACK_TEST_FINISH_COPY_MIB ?? "1024");
/** A 1 GiB copy, its two manifests and the re-proof take minutes, not 5 s. */
const COPY_TIMEOUT_MS = 30 * 60 * 1000;
const STEP_TIMEOUT_MS = 5 * 60 * 1000;

async function docker(args: readonly string[]): Promise<string> {
  const child = Bun.spawn(["docker", ...args], {
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  if (code !== 0) {
    throw new Error(`docker ${args[0]} failed: ${stderr.trim()}`);
  }
  return stdout;
}
async function removeCreated() {
  // Every volume this run made carries its label; a case that timed out or
  // threw before recording a name still leaves nothing behind.
  const labelled = await docker([
    "volume",
    "ls",
    "-q",
    "--filter",
    `label=${LABEL}`,
  ]).catch(() => "");
  for (const name of new Set([
    ...created,
    ...labelled.split("\n").filter((line) => line.length > 0),
  ])) {
    await docker(["volume", "rm", name]).catch(() => undefined);
  }
  created.clear();
}
afterEach(async () => {
  await closeSeedFixtures();
  await removeCreated();
});
afterAll(removeCreated);

/** A source with varied owners and modes, a hard link, a symlink, a FIFO,
 * a sparse file, user xattrs, a POSIX ACL and `mib` MiB of random bytes. */
async function source(mib = 16): Promise<string> {
  const name = `hack-test-2905-src-${run}-${randomBytes(3).toString("hex")}`;
  await docker(["volume", "create", "--label", LABEL, name]);
  created.add(name);
  const script = `
set -euo pipefail
cd /src
mkdir -p etc/conf.d data/base/1 empty
for i in $(seq 1 2000); do d=data/base/$((i % 20)); mkdir -p $d; printf 'row %s\\n' $i > $d/f$i; done
dd if=/dev/urandom of=data/payload bs=1M count=${mib} status=none
echo secret > etc/conf.d/private; chmod 600 etc/conf.d/private; chown 999:999 etc/conf.d/private
echo shared > etc/shared; chmod 4755 etc/shared
ln etc/shared etc/shared.hard
ln -s ../etc/shared data/link
mkfifo data/pipe
truncate -s 2G data/sparse; printf tail >> data/sparse
chown -R 70:70 data/base; chmod 2775 data/base
chown 999:999 /src; chmod 700 /src
bun -e '
const { dlopen, FFIType, ptr } = require("bun:ffi");
const { symbols } = dlopen("/lib/" + (process.arch === "arm64" ? "aarch64" : "x86_64") + "-linux-gnu/libc.so.6", { lsetxattr: { args: [FFIType.ptr, FFIType.ptr, FFIType.ptr, FFIType.u64, FFIType.i32], returns: FFIType.i32 } });
const set = (path, key, value) => { if (symbols.lsetxattr(ptr(Buffer.from(path + "\\0")), ptr(Buffer.from(key + "\\0")), ptr(value), BigInt(value.length), 0) !== 0) throw new Error(key); };
set("/src/etc/shared", "user.origin", Buffer.from("adopted"));
set("/src/data", "user.dir", Buffer.from("tagged"));
// POSIX ACL v2: user::rw-, user:1234:r--, group::r--, mask::r--, other::---
const entry = (tag, perm, id) => { const b = Buffer.alloc(8); b.writeUInt16LE(tag, 0); b.writeUInt16LE(perm, 2); b.writeUInt32LE(id, 4); return b; };
set("/src/etc/conf.d/private", "system.posix_acl_access", Buffer.concat([Buffer.from([2,0,0,0]), entry(1,6,0xffffffff), entry(2,4,1234), entry(4,4,0xffffffff), entry(0x10,4,0xffffffff), entry(0x20,0,0xffffffff)]));
'
`;
  await docker([
    "run",
    "--rm",
    "--pull",
    "never",
    "--network",
    "none",
    "--label",
    LABEL,
    "--mount",
    `type=volume,src=${name},dst=/src`,
    "--entrypoint",
    "/bin/bash",
    IMAGE,
    "-c",
    script,
  ]);
  return name;
}

async function report(line: string) {
  const path = process.env.HACK_TEST_FINISH_COPY_REPORT;
  if (path) {
    await appendFile(path, `${line}\n`);
  }
}

async function track(store: NativeComposeGenerationStore) {
  for (const { name } of names(store)) {
    created.add(name);
  }
}

async function seedFrom(opts: {
  readonly store: NativeComposeGenerationStore;
  readonly sources: Readonly<Record<string, string>>;
  readonly after?: (target: NativeComposeSeedTarget) => Promise<void>;
}) {
  const { store, sources } = opts;
  const signal = new AbortController().signal;
  const copy = await createNativeComposeFinishCopy({
    identity: store.identity,
    signal,
  });
  const results: Record<string, NativeComposeFinishCopyResult> = {};
  const outcome = await store.withMutation(async (mutation) => {
    const generation = await publish(mutation);
    return await seedNativeComposeCommandStorage({
      store,
      mutation,
      generation,
      signal,
      assertFresh: async () => {},
      empty: async (target) => await copy.empty({ target: target.name }),
      fill: async (target) => {
        results[target.storage] = await copy.copy({
          storage: target.storage,
          source: sources[target.storage] ?? "",
          target: target.name,
        });
        await opts.after?.(target);
      },
    });
  });
  return { outcome, results, copy };
}

test(
  "a seeded target is a verified copy of its source and keeps its witness marker",
  async () => {
    const data = await source(MIB);
    const cache = await source();
    const store = await fixture();
    await track(store);
    const started = performance.now();
    const { outcome, results, copy } = await seedFrom({
      store,
      sources: { data, cache },
    });
    const total = Math.round(performance.now() - started);
    expect(outcome).toBe("complete");
    const saved = await store.loadCurrent();
    expect(saved.stopped).toBe(true);
    expect(saved.pending).toBeNull();
    expect(saved.storageWitnesses?.map((entry) => entry.state)).toEqual([
      "enrolled",
      "enrolled",
    ]);
    const after = await copy.measure({ source: data });
    for (const [storage, result] of Object.entries(results)) {
      expect(result.count).toBeGreaterThan(2000);
      await report(
        `copy ${storage} ${storage === "data" ? MIB : 16} MiB random: allocated=${result.allocated} apparent=${result.apparent} free_before=${result.free} copy_ms=${result.copyMs} verify_ms=${result.verifyMs} entries=${result.count}`
      );
    }
    await report(
      `seed total_ms=${total} (two targets: enroll, copy, manifest, re-proof, commit) free_after=${after.free}`
    );
    // The manifest notices an owner, an ACL or an xattr that differs.
    const [, dataTarget] = names(store);
    if (!dataTarget) {
      throw new Error("Expected the data target");
    }
    const verified = await copy.verify({
      source: data,
      target: dataTarget.name,
    });
    expect(verified.count).toBe(results.data?.count ?? -1);
    expect(verified.sha256).toBe(results.data?.sha256 ?? "");
    // Holes stay holes: the target allocates what the source allocates.
    const copied = await copy.measure({ source: dataTarget.name });
    await report(
      `target data: allocated=${copied.allocated} apparent=${copied.apparent} (source allocated=${results.data?.allocated} apparent=${results.data?.apparent})`
    );
    // Directory sizes may differ by a few blocks; file bytes are equal.
    expect(
      Math.abs(copied.apparent - (results.data?.apparent ?? 0))
    ).toBeLessThan(1024 * 1024);
    expect(copied.allocated).toBeLessThan(
      (results.data?.allocated ?? 0) * 1.05
    );
    const removeXattr = (path: string, key: string) =>
      `const { dlopen, FFIType, ptr } = require("bun:ffi");
const { symbols } = dlopen("/lib/" + (process.arch === "arm64" ? "aarch64" : "x86_64") + "-linux-gnu/libc.so.6", { lremovexattr: { args: [FFIType.ptr, FFIType.ptr], returns: FFIType.i32 } });
if (symbols.lremovexattr(ptr(Buffer.from("${path}\\0")), ptr(Buffer.from("${key}\\0"))) !== 0) process.exit(3);`;
    for (const [entrypoint, change] of [
      ["/bin/bash", "chown 0:0 /t/etc/conf.d/private"],
      ["/bin/bash", "chmod 644 /t/etc/shared.hard"],
      ["/bin/bash", "printf x >> /t/data/base/1/f1"],
      ["/bin/bash", "touch -d @0 /t/data/base/2/f2"],
      ["/bin/bash", "rm /t/data/pipe"],
      [
        "/usr/local/bin/bun",
        removeXattr("/t/etc/conf.d/private", "system.posix_acl_access"),
      ],
      ["/usr/local/bin/bun", removeXattr("/t/data", "user.dir")],
    ] as const) {
      await docker([
        "run",
        "--rm",
        "--pull",
        "never",
        "--network",
        "none",
        "--mount",
        `type=volume,src=${dataTarget.name},dst=/t,volume-nocopy`,
        "--entrypoint",
        entrypoint,
        IMAGE,
        entrypoint === "/bin/bash" ? "-c" : "-e",
        change,
      ]);
      await expect(
        copy.verify({ source: data, target: dataTarget.name })
      ).rejects.toThrow("does not match its source");
      // Put the target back to an exact copy before the next change.
      await copy.empty({ target: dataTarget.name });
      await copy.copy({
        storage: "data",
        source: data,
        target: dataTarget.name,
      });
    }
    // The originals are only ever mounted read-only: still present and equal.
    for (const original of [data, cache]) {
      expect(
        await docker(["volume", "inspect", "--format", "{{.Name}}", original])
      ).toBe(`${original}\n`);
    }
  },
  COPY_TIMEOUT_MS
);

test(
  "a fill that strips the witness marker is caught by the re-proof and the seed stays uncommitted",
  async () => {
    const data = await source();
    const cache = await source();
    const store = await fixture();
    await track(store);
    await expect(
      seedFrom({
        store,
        sources: { data, cache },
        after: async (target) => {
          await docker([
            "run",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            "--mount",
            `type=volume,src=${target.name},dst=/t,volume-nocopy`,
            "--entrypoint",
            "/usr/local/bin/bun",
            IMAGE,
            "-e",
            `const { dlopen, FFIType, ptr } = require("bun:ffi");
const fs = require("node:fs");
const { symbols } = dlopen("/lib/" + (process.arch === "arm64" ? "aarch64" : "x86_64") + "-linux-gnu/libc.so.6", { llistxattr: { args: [FFIType.ptr, FFIType.ptr, FFIType.u64], returns: FFIType.i64 }, lremovexattr: { args: [FFIType.ptr, FFIType.ptr], returns: FFIType.i32 } });
const p = Buffer.from("/t\\0"); const list = Buffer.alloc(4096);
const n = Number(symbols.llistxattr(ptr(p), ptr(list), 4096n));
for (const key of list.subarray(0, n).toString("latin1").split("\\0")) if (key.startsWith("user.hack.storage.")) symbols.lremovexattr(ptr(p), ptr(Buffer.from(key + "\\0")));`,
          ]);
        },
      })
    ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
    const pending = await store.loadCurrent();
    expect(pending.generation).toBeNull();
    expect(pending.pending?.operation).toBe("seed");
    // Abandon removes exactly this seed's targets; the originals stay.
    await store.withMutation(
      async (mutation) =>
        await abandonNativeComposeUnusedSeed({
          store,
          mutation,
          signal: new AbortController().signal,
          assertFresh: async () => {},
          remove: removeNativeComposeUnusedSeedVolumes,
        })
    );
    const listed = await docker(["volume", "ls", "-q"]);
    for (const { name } of names(store)) {
      expect(listed).not.toContain(name);
    }
    for (const original of [data, cache]) {
      expect(listed).toContain(original);
    }
    expect((await store.loadCurrent()).pending).toBeNull();
  },
  STEP_TIMEOUT_MS
);

test(
  "abandon refuses a target that a container references",
  async () => {
    const data = await source();
    const cache = await source();
    const store = await fixture();
    await track(store);
    const holder = `hack-test-2905-holder-${run}`;
    await expect(
      seedFrom({
        store,
        sources: { data, cache },
        after: async (target) => {
          if (target.storage === "data") {
            await docker([
              "create",
              "--name",
              holder,
              "--label",
              LABEL,
              "--mount",
              `type=volume,src=${target.name},dst=/t`,
              IMAGE,
            ]);
            throw new Error("private copy interrupted");
          }
        },
      })
    ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
    try {
      await expect(
        store.withMutation(
          async (mutation) =>
            await abandonNativeComposeUnusedSeed({
              store,
              mutation,
              signal: new AbortController().signal,
              assertFresh: async () => {},
              remove: removeNativeComposeUnusedSeedVolumes,
            })
        )
      ).rejects.toMatchObject({ code: "E_NATIVE_PROJECT_UNSUPPORTED" });
      expect((await store.loadCurrent()).pending?.operation).toBe("seed");
    } finally {
      await docker(["rm", holder]);
    }
    await store.withMutation(
      async (mutation) =>
        await abandonNativeComposeUnusedSeed({
          store,
          mutation,
          signal: new AbortController().signal,
          assertFresh: async () => {},
          remove: removeNativeComposeUnusedSeedVolumes,
        })
    );
    expect((await store.loadCurrent()).pending).toBeNull();
  },
  STEP_TIMEOUT_MS
);

test(
  "the copy refuses a target that is not empty",
  async () => {
    const data = await source();
    const cache = await source();
    const store = await fixture();
    await track(store);
    let second = false;
    await expect(
      seedFrom({
        store,
        sources: { data, cache },
        after: async (target) => {
          if (target.storage === "cache" && !second) {
            second = true;
            const copy = await createNativeComposeFinishCopy({
              identity: store.identity,
              signal: new AbortController().signal,
            });
            await copy.copy({
              storage: target.storage,
              source: data,
              target: target.name,
            });
          }
        },
      })
    ).rejects.toMatchObject({ code: "E_NATIVE_COMPOSE_UNCERTAIN" });
    expect((await store.loadCurrent()).pending?.operation).toBe("seed");
  },
  STEP_TIMEOUT_MS
);

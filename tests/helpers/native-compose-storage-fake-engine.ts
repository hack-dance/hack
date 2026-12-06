import { mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  type NativeComposeGenerationStore,
  type NativeComposeMutation,
  openNativeComposeGenerationStore,
} from "../../src/lib/native-compose-generation.ts";
import { nativeComposeStorageVolumeName } from "../../src/lib/native-compose-renderer.ts";
import {
  captureNativeComposeStorageXattrCarrier,
  type NativeComposeStorageXattrArtifact,
  type NativeComposeStorageXattrInvocation,
  type NativeComposeStorageXattrPorts,
} from "../../src/lib/native-compose-storage-witness-xattr-carrier.ts";
import { encodeNativeComposeStorageXattrResponse } from "../../src/lib/native-compose-storage-witness-xattr-codec.ts";
import { runNativeComposeStorageXattrHelper } from "../../src/lib/native-compose-storage-witness-xattr-helper.ts";
import { mkdirOwnedFixture } from "./owned-fixture.ts";

/**
 * A two-storage native generation on a fake engine. The fake carrier runs the
 * real xattr helper decision code against an in-memory root per volume, so
 * every enrollment, marker seed and re-proof follows the production protocol;
 * only Docker itself is replaced. Call `closeSeedFixtures` in `afterEach`.
 */
export const engineId = "d".repeat(64);
export const createdAt = "2026-12-05T12:00:00Z";
const artifact: NativeComposeStorageXattrArtifact = {
  version: 1,
  imageId: `sha256:${"a".repeat(64)}`,
  platform: "linux/amd64",
  bunVersion: "1.4.4",
  bunHash: "b".repeat(64),
  libcHash: "c".repeat(64),
  helperHash: "e".repeat(64),
  kernelAbi: 1,
};
const roots: string[] = [];
const stores: NativeComposeGenerationStore[] = [];
export async function closeSeedFixtures(): Promise<void> {
  await Promise.all(stores.splice(0).map((store) => store.close()));
  await Promise.all(
    roots.splice(0).map((path) => rm(path, { recursive: true, force: true }))
  );
}

export async function fixture() {
  const root = await realpath(await mkdtemp(join(tmpdir(), "native-seed-")));
  roots.push(root);
  await mkdirOwnedFixture(join(root, ".hack"));
  await Bun.write(
    join(root, ".hack", "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: "seed" })
  );
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
  });
  stores.push(store);
  return store;
}

export const storages = ["cache", "data"] as const;
export function names(store: NativeComposeGenerationStore) {
  return storages.map((storage) => ({
    storage,
    name: nativeComposeStorageVolumeName({
      runtimeIdentity: store.identity.composeProject,
      storage,
    }),
  }));
}

export async function publish(mutation: NativeComposeMutation) {
  const reservation = mutation.reserveGeneration();
  const labels = {
    "io.hack.native-config.version": "1",
    "io.hack.native-config.instance": reservation.identity.composeProject,
    "io.hack.native-config.owner": reservation.identity.ownerToken,
  };
  const volumes = Object.fromEntries(
    storages.map((storage) => [
      storage,
      {
        name: nativeComposeStorageVolumeName({
          runtimeIdentity: reservation.identity.composeProject,
          storage,
        }),
        labels: { ...labels, "io.hack.native-config.storage": storage },
      },
    ])
  );
  return await mutation.publish({
    reservation,
    profiles: [],
    inputRevision: "a".repeat(64),
    assertFresh: async () => {},
    composeJson: JSON.stringify({
      name: reservation.identity.composeProject,
      services: {
        app: {
          image: "synthetic:1",
          labels: {
            ...labels,
            "io.hack.native-config.generation": reservation.generationId,
            "io.hack.native-config.workload": "service",
          },
        },
      },
      volumes,
    }),
  });
}

type Volume = {
  readonly name: string;
  readonly storage: string;
  readonly createdAt: string;
};
/** A fake engine: volumes, one in-memory root and xattr map per volume, and
 * a project container list. */
export function engine(store: NativeComposeGenerationStore) {
  const volumes = new Map<string, Volume>();
  const attributes = new Map<string, Map<string, Uint8Array>>();
  const contents = new Map<string, string[]>();
  const calls: string[] = [];
  const state = {
    failProvision: null as string | null,
    workloads: [] as string[],
  };
  let inode = 100;
  const rootInode = new Map<string, string>();
  let nextId = 1;
  const ports: NativeComposeStorageXattrPorts = {
    async inspect(selection) {
      const volume = volumes.get(selection.name) ?? null;
      return {
        engineId,
        runtimeIdentity: store.identity.composeProject,
        ownerToken: store.identity.ownerToken,
        ...selection,
        volume,
        mountpoint: volume
          ? `/var/lib/docker/volumes/${selection.name}/_data`
          : null,
        driver: volume ? "local" : null,
        options: volume ? {} : null,
        holders: [],
      };
    },
    async provision(selection) {
      calls.push(`provision:${selection.storage}`);
      if (state.failProvision === selection.storage) {
        throw new Error("private create uncertainty");
      }
      volumes.set(selection.name, {
        name: selection.name,
        storage: selection.storage,
        createdAt,
      });
      attributes.set(selection.name, new Map());
      contents.set(selection.name, []);
      rootInode.set(selection.name, String(inode++));
    },
    async invoke(input: NativeComposeStorageXattrInvocation) {
      const name = input.target.name;
      calls.push(`${input.request.operation}:${input.target.storage}`);
      const carrierId = (nextId++).toString(16).padStart(64, "0");
      await input.recordCreated({ id: carrierId, createdAt });
      const root = {
        device: "1",
        inode: rootInode.get(name) ?? "1",
        uid: 0,
        gid: 0,
      };
      const marks = attributes.get(name) ?? new Map<string, Uint8Array>();
      const response = runNativeComposeStorageXattrHelper({
        request: input.request,
        kernel: {
          effectiveUid: () => input.uid,
          effectiveGid: () => input.gid,
          probeRoot: () => root,
          openRoot: () => 42,
          statRoot: () => root,
          createXattr: (_, key, bytes) => {
            if (input.readonly || marks.has(key)) {
              throw new Error("EEXIST/EROFS");
            }
            marks.set(key, new Uint8Array(bytes));
          },
          syncRoot: () => {},
          readXattr: (_, key) => marks.get(key) ?? new Uint8Array(),
          closeRoot: () => {},
        },
      });
      return {
        artifact: input.artifact,
        carrierId,
        carrierCreatedAt: createdAt,
        engineId,
        invocationId: input.invocationId,
        readonly: input.readonly,
        uid: input.uid,
        gid: input.gid,
        target: input.target,
        scope: input.scope,
        response: encodeNativeComposeStorageXattrResponse(response),
        outcome: "complete",
        exitCode: response.outcome === "refused" ? 1 : 0,
        stopped: {
          id: carrierId,
          running: false,
          pid: 0,
          exitCode: response.outcome === "refused" ? 1 : 0,
        },
        containersAfterCleanup: [],
      };
    },
  };
  const commandPorts = {
    engine: async () => engineId,
    carrier: async (opts: {
      readonly signal: AbortSignal;
      readonly deadline: number;
    }) =>
      captureNativeComposeStorageXattrCarrier({
        artifact,
        ports,
        signal: opts.signal,
        deadline: opts.deadline,
      }),
    volumeNames: async () => [...volumes.keys()],
    workloads: async () => state.workloads,
  };
  return { volumes, attributes, contents, calls, state, commandPorts };
}

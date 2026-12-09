import { posix } from "node:path";
import { isRecord } from "./guards.ts";
import { markNativeComposeEngineInventoryRefusal } from "./native-compose-effect-diagnostics.ts";
import type { NativeComposeMaterialBinding } from "./native-compose-generation.ts";
import type { createNativeComposeProbe } from "./native-compose-ownership.ts";
import { nativeComposeVolumeCreatedAt } from "./native-compose-retained-storage.ts";
import {
  checkNativeComposeStorageXattrTarget,
  type NativeComposeStorageXattrTarget,
} from "./native-compose-storage-witness-xattr-carrier.ts";
import { refuseNativeComposeStorageXattr as refuse } from "./native-compose-storage-witness-xattr-codec.ts";

const ID = /^[a-f0-9]{64}$/;
const NAME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,254}$/;
const STORAGE = /^[a-z0-9][a-z0-9._-]{0,62}$/;
const PREFIX = "io.hack.native-config";
const TRAILING_SEPARATOR = /\/+$/;
const VOLUME = `{"name":{{json .Name}},"createdAt":{{json .CreatedAt}},"driver":{{json .Driver}},"options":{{json .Options}},"mountpoint":{{json .Mountpoint}},"project":{{json (index .Labels "com.docker.compose.project")}},"instance":{{json (index .Labels "${PREFIX}.instance")}},"owner":{{json (index .Labels "${PREFIX}.owner")}},"version":{{json (index .Labels "${PREFIX}.version")}},"storage":{{json (index .Labels "${PREFIX}.storage")}},"provision":{{json (index .Labels "${PREFIX}.storage-provision")}}}`;
const HOLDER = `{"id":{{json .Id}},"createdAt":{{json .Created}},"mounts":{{json .Mounts}},"running":{{json .State.Running}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"instance":{{json (index .Config.Labels "${PREFIX}.instance")}},"owner":{{json (index .Config.Labels "${PREFIX}.owner")}},"version":{{json (index .Config.Labels "${PREFIX}.version")}},"generation":{{json (index .Config.Labels "${PREFIX}.generation")}},"carrier":{{json (index .Config.Labels "io.hack.storage-witness.carrier")}},"carrierOwner":{{json (index .Config.Labels "io.hack.storage-witness.owner")}},"carrierGeneration":{{json (index .Config.Labels "io.hack.storage-witness.generation")}}}`;
/**
 * Complete observations one holder read may take while the engine's container or
 * volume list changes under it. Every attempt repeats the whole read; none relaxes
 * a check, and only a result fenced by two identical inventories is returned.
 */
export const NATIVE_COMPOSE_STORAGE_INVENTORY_ATTEMPTS = 8;
const INVENTORY_CHANGED = Symbol("native-compose-storage-inventory-changed");
type Probe = ReturnType<typeof createNativeComposeProbe>;
type Selection = { readonly name: string; readonly storage: string };
function captureSelection(value: Selection): Selection {
  const { name, storage } = value;
  if (
    !(
      typeof name === "string" &&
      NAME.test(name) &&
      typeof storage === "string" &&
      STORAGE.test(storage)
    )
  ) {
    return refuse();
  }
  return Object.freeze({ name, storage });
}
/** A parent or child bind exposes the selected root too. Normalize complete paths,
 * then compare separator boundaries so a similarly named sibling stays independent. */
export function nativeComposeStorageDockerPathsOverlap(
  left: string,
  right: string
): boolean {
  if (!(posix.isAbsolute(left) && posix.isAbsolute(right))) {
    return false;
  }
  const a = posix.normalize(left).replace(TRAILING_SEPARATOR, "") || "/";
  const b = posix.normalize(right).replace(TRAILING_SEPARATOR, "") || "/";
  return (
    a === b ||
    a === "/" ||
    b === "/" ||
    a.startsWith(`${b}/`) ||
    b.startsWith(`${a}/`)
  );
}

function rows(text: string): Record<string, unknown>[] {
  if (text.trim() === "") {
    return [];
  }
  return text
    .trim()
    .split("\n")
    .map((line) => {
      const value: unknown = JSON.parse(line);
      return isRecord(value) ? value : refuse();
    });
}
function strings(text: string, pattern: RegExp): string[] {
  const result =
    text.trim() === ""
      ? []
      : text
          .trim()
          .split("\n")
          .map((line) => {
            const value: unknown = JSON.parse(line);
            return typeof value === "string" && pattern.test(value)
              ? value
              : refuse();
          });
  if (new Set(result).size !== result.length) {
    return refuse();
  }
  return result.sort();
}
async function volumes(probe: Probe): Promise<string[]> {
  return strings(
    await probe(["volume", "ls", "--format", "{{json .Name}}"]),
    NAME
  );
}
async function containers(probe: Probe): Promise<string[]> {
  return strings(
    await probe([
      "container",
      "ls",
      "-a",
      "--no-trunc",
      "--format",
      "{{json .ID}}",
    ]),
    ID
  );
}
/** True only for an observed different list. A read that fails here decides
 * nothing, so the caller keeps its original failure. */
async function containersMoved(
  probe: Probe,
  before: readonly string[]
): Promise<boolean> {
  try {
    return JSON.stringify(await containers(probe)) !== JSON.stringify(before);
  } catch {
    return false;
  }
}
export async function inspectNativeComposeStorageDockerVolume(opts: {
  readonly probe: Probe;
  readonly selection: Selection;
  readonly current: NativeComposeMaterialBinding;
}): Promise<Record<string, unknown>> {
  const { probe, current } = opts;
  const selection = captureSelection(opts.selection);
  const values = rows(
    await probe(["volume", "inspect", "--format", VOLUME, selection.name])
  );
  if (values.length !== 1) {
    return refuse();
  }
  const value = values[0] ?? refuse();
  if (
    !(
      value.name === selection.name &&
      nativeComposeVolumeCreatedAt(value.createdAt) &&
      value.project === current.identity.composeProject &&
      value.instance === current.identity.composeProject &&
      value.owner === current.identity.ownerToken &&
      value.version === "1" &&
      value.storage === selection.storage &&
      value.driver === "local" &&
      value.mountpoint === `/var/lib/docker/volumes/${selection.name}/_data` &&
      (value.options === null ||
        (isRecord(value.options) && Object.keys(value.options).length === 0))
    )
  ) {
    return refuse();
  }
  return value;
}

/** A named mount may recreate a missing name during container creation. Recheck
 * its admitted metadata before start; a new footprint grants no seed or workload. */
export async function assertNativeComposeStorageDockerCarrierVolume(opts: {
  readonly probe: Probe;
  readonly current: NativeComposeMaterialBinding;
  readonly target: NativeComposeStorageXattrTarget;
}): Promise<void> {
  const { probe, current } = opts;
  const selection = captureSelection(opts.target);
  const createdAt = opts.target.volume?.createdAt;
  const mountpoint = opts.target.mountpoint;
  if (
    !nativeComposeVolumeCreatedAt(createdAt) ||
    typeof mountpoint !== "string"
  ) {
    return refuse();
  }
  const volume = await inspectNativeComposeStorageDockerVolume({
    probe,
    current,
    selection,
  });
  if (volume.createdAt !== createdAt || volume.mountpoint !== mountpoint) {
    return refuse();
  }
}

type Observation = {
  readonly probe: Probe;
  readonly selection: Selection;
  readonly current: NativeComposeMaterialBinding;
  readonly engineId: string;
  readonly stopped: boolean;
  /** Only the separately inspected exact created helper may be excluded. */
  readonly carrier?: {
    readonly id: string;
    readonly createdAt: string;
    readonly invocationId: string;
  };
};

/** The fixed refusal, marked so its boundary names the engine inventory as the cause. */
function refuseInventoryChanged(): never {
  try {
    return refuse();
  } catch (error) {
    if (typeof error === "object" && error !== null) {
      markNativeComposeEngineInventoryRefusal(error);
    }
    throw error;
  }
}

/** Complete holder reads include foreign containers. The two inventories and selected
 * volume reread are observed fences; they do not claim an atomic daemon transaction.
 *
 * Another container or volume created or removed on the engine during the read
 * moves an inventory. That attempt proves nothing and is discarded whole; the
 * read then starts again from the engine identity, up to
 * {@link NATIVE_COMPOSE_STORAGE_INVENTORY_ATTEMPTS} times. A returned target
 * always comes from one attempt whose two inventories were identical, so a new
 * holder of the selected volume is read and judged like any other holder. */
export async function observeNativeComposeStorageDockerTarget(
  opts: Observation
): Promise<NativeComposeStorageXattrTarget> {
  const selection = captureSelection(opts.selection);
  for (
    let attempt = 1;
    attempt <= NATIVE_COMPOSE_STORAGE_INVENTORY_ATTEMPTS;
    attempt++
  ) {
    const observed = await observeOnce({ ...opts, selection });
    if (observed !== INVENTORY_CHANGED) {
      return observed;
    }
  }
  return refuseInventoryChanged();
}

/** One batch of holder rows, or the marker when the batch could not be read
 * because the container list moved under it. */
async function inspectBatch(opts: {
  readonly probe: Probe;
  readonly batch: readonly string[];
  readonly beforeContainers: readonly string[];
}): Promise<Record<string, unknown>[] | typeof INVENTORY_CHANGED> {
  const { probe, batch, beforeContainers } = opts;
  let values: Record<string, unknown>[];
  try {
    values = rows(
      await probe(["container", "inspect", "--format", HOLDER, ...batch])
    );
  } catch (error) {
    // Docker fails the whole inspect when a listed container is already gone.
    if (await containersMoved(probe, beforeContainers)) {
      return INVENTORY_CHANGED;
    }
    throw error;
  }
  if (
    values.length !== batch.length ||
    new Set(values.map((value) => value.id)).size !== batch.length
  ) {
    return (await containersMoved(probe, beforeContainers))
      ? INVENTORY_CHANGED
      : refuse();
  }
  return values;
}

/** The closing fence: the volume list, then the container list, against the
 * lists the attempt began with. A failed read here keeps its own failure. */
async function inventoryMoved(opts: {
  readonly probe: Probe;
  readonly beforeVolumes: readonly string[];
  readonly beforeContainers: readonly string[];
}): Promise<boolean> {
  return (
    JSON.stringify(await volumes(opts.probe)) !==
      JSON.stringify(opts.beforeVolumes) ||
    JSON.stringify(await containers(opts.probe)) !==
      JSON.stringify(opts.beforeContainers)
  );
}

async function observeOnce(
  opts: Observation
): Promise<NativeComposeStorageXattrTarget | typeof INVENTORY_CHANGED> {
  const { probe, current, engineId, stopped, selection } = opts;
  if (
    JSON.parse(await probe(["info", "--format", "{{json .ID}}"])) !== engineId
  ) {
    return refuse();
  }
  const beforeVolumes = await volumes(probe);
  const volume = beforeVolumes.includes(selection.name)
    ? await inspectNativeComposeStorageDockerVolume({
        probe,
        current,
        selection,
      })
    : null;
  const beforeContainers = await containers(probe);
  const holders: Record<string, unknown>[] = [];
  for (let offset = 0; offset < beforeContainers.length; offset += 128) {
    const batch = beforeContainers.slice(offset, offset + 128);
    const values = await inspectBatch({ probe, batch, beforeContainers });
    if (values === INVENTORY_CHANGED) {
      return INVENTORY_CHANGED;
    }
    for (const value of values) {
      if (
        !(
          typeof value.id === "string" &&
          batch.includes(value.id) &&
          Array.isArray(value.mounts)
        )
      ) {
        return refuse();
      }
      let selected = false;
      for (const mount of value.mounts) {
        if (
          !(
            isRecord(mount) &&
            typeof mount.Type === "string" &&
            typeof mount.Source === "string" &&
            typeof mount.Destination === "string" &&
            typeof mount.RW === "boolean"
          )
        ) {
          return refuse();
        }
        if (
          (mount.Type === "volume" && mount.Name === selection.name) ||
          nativeComposeStorageDockerPathsOverlap(
            mount.Source,
            `/var/lib/docker/volumes/${selection.name}/_data`
          )
        ) {
          selected = true;
        }
      }
      if (!selected) {
        continue;
      }
      if (opts.carrier && value.id === opts.carrier.id) {
        if (
          !(
            value.createdAt === opts.carrier.createdAt &&
            value.carrier === opts.carrier.invocationId &&
            value.carrierOwner === current.identity.ownerToken &&
            value.carrierGeneration === current.generationId &&
            value.running === false
          )
        ) {
          return refuse();
        }
        continue;
      }
      if (
        !(
          value.project === current.identity.composeProject &&
          value.instance === current.identity.composeProject &&
          value.owner === current.identity.ownerToken &&
          value.version === "1"
        )
      ) {
        return refuse();
      }
      holders.push({
        id: value.id,
        runtimeIdentity: value.project,
        ownerToken: value.owner,
        generationId: value.generation,
        running: value.running,
      });
    }
  }
  const repeated = volume
    ? await inspectNativeComposeStorageDockerVolume({
        probe,
        current,
        selection,
      })
    : null;
  // The selected volume itself changing is never retried.
  if (JSON.stringify(repeated) !== JSON.stringify(volume)) {
    return refuse();
  }
  if (await inventoryMoved({ probe, beforeVolumes, beforeContainers })) {
    return INVENTORY_CHANGED;
  }
  if (
    JSON.parse(await probe(["info", "--format", "{{json .ID}}"])) !== engineId
  ) {
    return refuse();
  }
  return checkNativeComposeStorageXattrTarget({
    current,
    engineId,
    selection,
    stopped,
    value: {
      engineId,
      runtimeIdentity: current.identity.composeProject,
      ownerToken: current.identity.ownerToken,
      name: selection.name,
      storage: selection.storage,
      volume: volume
        ? {
            name: selection.name,
            storage: selection.storage,
            createdAt: volume.createdAt,
          }
        : null,
      mountpoint: volume?.mountpoint ?? null,
      driver: volume ? "local" : null,
      options: volume ? {} : null,
      holders,
    },
  });
}

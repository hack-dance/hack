import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import type {
  NativeComposeIdentity,
  NativeComposeMutation,
} from "./native-compose-generation.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import type { NativeComposeRetainedVolume } from "./native-compose-retained-storage.ts";

/**
 * `hack down --remove-data` for a native-format project on the Compose
 * backend (HACK-3019): remove the instance's owned data volumes once its stop
 * completed and was saved.
 *
 * The targets are the receipt's retained storage facts, never a name match
 * (see `NativeComposeMutation.removeRetainedData`). A volume is removed only
 * when the engine still reports it with this instance's Compose project,
 * instance and owner labels, the recorded storage key and the recorded birth,
 * and no container (running or stopped) references it. `docker volume rm`
 * runs without force, so the engine also refuses a volume still in use. Every
 * target is checked before the first removal, and again right before its own.
 */

const VOLUME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,254}$/;
const INSPECT_FORMAT =
  '{"createdAt":{{json .CreatedAt}},"project":{{json (index .Labels "com.docker.compose.project")}},"version":{{json (index .Labels "io.hack.native-config.version")}},"instance":{{json (index .Labels "io.hack.native-config.instance")}},"owner":{{json (index .Labels "io.hack.native-config.owner")}},"storage":{{json (index .Labels "io.hack.native-config.storage")}}}';

/** The engine side; replaceable in tests. */
export type NativeComposeDataVolumeEngine = {
  /** "absent" when no volume has the name; throws when it is not this one. */
  readonly check: (input: {
    readonly identity: NativeComposeIdentity;
    readonly target: NativeComposeRetainedVolume;
    readonly signal: AbortSignal;
  }) => Promise<"present" | "absent">;
  readonly remove: (input: {
    readonly target: NativeComposeRetainedVolume;
    readonly signal: AbortSignal;
  }) => Promise<void>;
};

export class NativeComposeDataVolumeRefusal extends Error {
  constructor() {
    super("A data volume does not match this project's record.");
    this.name = "NativeComposeDataVolumeRefusal";
  }
}

function refuse(): never {
  throw new NativeComposeDataVolumeRefusal();
}

function lines(output: string): unknown[] {
  return output
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line) as unknown);
}

/** Docker CLI engine, through the same probe as the ownership reads. */
export const dockerNativeComposeDataVolumes: NativeComposeDataVolumeEngine = {
  async check({ identity, target, signal }) {
    if (!VOLUME.test(target.name)) {
      return refuse();
    }
    const probe = createNativeComposeProbe({ signal });
    const names = lines(
      await probe(["volume", "ls", "--format", "{{json .Name}}"])
    );
    if (!names.includes(target.name)) {
      return "absent";
    }
    const [value] = lines(
      await probe([
        "volume",
        "inspect",
        "--format",
        INSPECT_FORMAT,
        target.name,
      ])
    );
    if (
      !(
        isRecord(value) &&
        value.project === identity.composeProject &&
        value.instance === identity.composeProject &&
        value.owner === identity.ownerToken &&
        value.version === "1" &&
        value.storage === target.storage &&
        value.createdAt === target.createdAt
      )
    ) {
      return refuse();
    }
    const holders = (
      await probe([
        "container",
        "ls",
        "--all",
        "--no-trunc",
        "--filter",
        `volume=${target.name}`,
        "--format",
        "{{json .ID}}",
      ])
    ).trim();
    if (holders !== "") {
      return refuse();
    }
    return "present";
  },
  async remove({ target, signal }) {
    const probe = createNativeComposeProbe({ signal });
    if ((await probe(["volume", "rm", target.name])).trim() !== target.name) {
      refuse();
    }
  },
};

/** A removal that stopped part-way, or refused before the first volume. */
export class NativeComposeDataRemovalError extends HackCliError {
  constructor(opts: {
    readonly removed: readonly string[];
    readonly kept: readonly string[];
    readonly refused: boolean;
  }) {
    const why = opts.refused
      ? "a data volume no longer matches what Hack recorded for this project (its labels or creation time changed, or a container still uses it)"
      : "a removal failed or was cancelled";
    const count = (n: number) => `${n} data ${n === 1 ? "volume" : "volumes"}`;
    const retry = opts.refused
      ? ""
      : " Run hack down --remove-data again to retry.";
    super({
      code: "E_COMPOSE_FAILED",
      message:
        opts.removed.length === 0
          ? `hack down --remove-data stopped the project but removed no data: ${why}. Every data volume is kept.${retry}`
          : `hack down --remove-data stopped the project and removed ${count(opts.removed.length)}, then stopped: ${why}. ${count(opts.kept.length)} kept.${retry}`,
      detail: {
        removedVolumes: [...opts.removed],
        keptVolumes: [...opts.kept],
      },
    });
  }
}

export type NativeComposeDataRemoval = {
  /** The volumes this command removed, in removal order. */
  readonly removed: readonly string[];
};

/**
 * Remove the stopped instance's owned data volumes inside the stop's
 * mutation. A refusal or failure throws {@link NativeComposeDataRemovalError}
 * naming what was removed and what is kept.
 */
export async function removeNativeComposeStoppedData(opts: {
  readonly identity: NativeComposeIdentity;
  readonly mutation: NativeComposeMutation;
  readonly signal: AbortSignal;
  readonly engine?: NativeComposeDataVolumeEngine;
}): Promise<NativeComposeDataRemoval> {
  const engine = opts.engine ?? dockerNativeComposeDataVolumes;
  const removed: string[] = [];
  let targets: readonly NativeComposeRetainedVolume[] = [];
  try {
    await opts.mutation.removeRetainedData({
      verify: async (all) => {
        targets = all;
        for (const target of all) {
          await engine.check({
            identity: opts.identity,
            target,
            signal: opts.signal,
          });
        }
      },
      remove: async (target) => {
        const present = await engine.check({
          identity: opts.identity,
          target,
          signal: opts.signal,
        });
        if (present === "present") {
          await engine.remove({ target, signal: opts.signal });
          removed.push(target.name);
        }
      },
    });
  } catch (error) {
    throw new NativeComposeDataRemovalError({
      removed,
      kept: targets
        .map((target) => target.name)
        .filter((name) => !removed.includes(name)),
      refused: error instanceof NativeComposeDataVolumeRefusal,
    });
  }
  return { removed };
}

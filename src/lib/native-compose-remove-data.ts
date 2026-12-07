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
  /** The names among `targets` that no engine volume has. */
  readonly absent: (input: {
    readonly targets: readonly NativeComposeRetainedVolume[];
    readonly signal: AbortSignal;
  }) => Promise<readonly string[]>;
};

/** Bound of the fresh check after a removal whose outcome is unknown. */
const RECONCILE_TIMEOUT_MS = 15_000;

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
  async absent({ targets, signal }) {
    const probe = createNativeComposeProbe({ signal });
    const names = lines(
      await probe(["volume", "ls", "--format", "{{json .Name}}"])
    );
    return targets
      .map((target) => target.name)
      .filter((name) => !names.includes(name));
  },
};

/** A removal that stopped part-way, or refused before the first volume. */
export class NativeComposeDataRemovalError extends HackCliError {
  constructor(opts: {
    readonly removed: readonly string[];
    readonly kept: readonly string[];
    /** A removal whose outcome could not be read back: removed or kept. */
    readonly uncertain: readonly string[];
    readonly refused: boolean;
  }) {
    const why = opts.refused
      ? "a data volume no longer matches what Hack recorded for this project (its labels or creation time changed, or a container still uses it)"
      : "a removal failed or was cancelled";
    const count = (n: number) => `${n} data ${n === 1 ? "volume" : "volumes"}`;
    const unknown =
      opts.uncertain.length === 0
        ? ""
        : ` Whether ${opts.uncertain.join(", ")} was removed is unknown.`;
    const retry = opts.refused
      ? ""
      : " Run hack down --remove-data again to retry.";
    const kept =
      opts.removed.length === 0 && opts.uncertain.length === 0
        ? "Every data volume is kept."
        : `${count(opts.kept.length)} kept.`;
    super({
      code: "E_COMPOSE_FAILED",
      message:
        opts.removed.length === 0
          ? `hack down --remove-data stopped the project but removed no data: ${why}. ${kept}${unknown}${retry}`
          : `hack down --remove-data stopped the project and removed ${count(opts.removed.length)}, then stopped: ${why}. ${kept}${unknown}${retry}`,
      detail: {
        removedVolumes: [...opts.removed],
        keptVolumes: [...opts.kept],
        uncertainVolumes: [...opts.uncertain],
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
  const uncertain: string[] = [];
  let targets: readonly NativeComposeRetainedVolume[] = [];
  const check = (target: NativeComposeRetainedVolume, signal: AbortSignal) =>
    engine.check({ identity: opts.identity, target, signal });
  try {
    await opts.mutation.removeRetainedData({
      verify: async (all) => {
        targets = all;
        for (const target of all) {
          await check(target, opts.signal);
        }
      },
      remove: async (target) => {
        if ((await check(target, opts.signal)) === "absent") {
          return;
        }
        try {
          await engine.remove({ target, signal: opts.signal });
        } catch (error) {
          // The engine may have removed it before the probe failed or was
          // cancelled. A fresh, bounded check decides; only "absent" counts.
          const after = await check(
            target,
            AbortSignal.timeout(RECONCILE_TIMEOUT_MS)
          ).catch(() => null);
          if (after !== "absent") {
            if (after === null) {
              uncertain.push(target.name);
            }
            throw error;
          }
        }
        removed.push(target.name);
      },
    });
  } catch (error) {
    throw new NativeComposeDataRemovalError({
      removed,
      kept: targets
        .map((target) => target.name)
        .filter(
          (name) => !(removed.includes(name) || uncertain.includes(name))
        ),
      uncertain,
      refused: error instanceof NativeComposeDataVolumeRefusal,
    });
  }
  return { removed };
}

/**
 * Before the stop of a `down --remove-data`: forget the retained facts of
 * volumes the engine no longer lists (see
 * `NativeComposeMutation.forgetAbsentRetainedData`). Returns their names.
 */
export async function forgetNativeComposeAbsentData(opts: {
  readonly mutation: NativeComposeMutation;
  readonly signal: AbortSignal;
  readonly engine?: NativeComposeDataVolumeEngine;
}): Promise<readonly string[]> {
  const engine = opts.engine ?? dockerNativeComposeDataVolumes;
  return await opts.mutation.forgetAbsentRetainedData({
    absent: (targets) => engine.absent({ targets, signal: opts.signal }),
  });
}

import { isDeepStrictEqual } from "node:util";
import { HackCliError } from "../lib/cli-result.ts";
import {
  readLifecycleState,
  resolveLifecycleStatePath,
} from "../lib/lifecycle-runtime.ts";
import {
  hasCode,
  readPrivate,
  sameFile,
} from "../lib/native-compose-private-state.ts";
import {
  type ProjectSharedHelperConfig,
  selectDirectHelperStop,
} from "../lib/project-shared-helpers.ts";
import type {
  NativeProjectRun,
  NativeProjectRunScope,
} from "./native-project-run.ts";

type Check = () => Promise<void>;

export interface DirectLifecycle {
  readonly projectName: string;
  readonly composeProject: string;
  readonly helpers?: readonly ProjectSharedHelperConfig[];
  readonly stopSession: (assertFresh: Check) => Promise<void>;
  readonly hackDir?: string;
}

function uncertain(): never {
  throw new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message:
      "Could not confirm the original lifecycle session stopped. Shared helpers were retained. Check the original project before retrying hack down.",
  });
}

/** A completed session leaves an empty journal. Absence alone cannot prove
 * cleanup once this run has recorded a session epoch. */
async function readController(
  scope: NativeProjectRunScope,
  project: string,
  requireJournal = false
) {
  const path = resolveLifecycleStatePath(scope);
  const read = () =>
    readPrivate(path, 1024 * 1024).catch((error: unknown) => {
      if (!requireJournal && hasCode(error, "ENOENT")) {
        return null;
      }
      return uncertain();
    });
  const before = await read();
  const entries = await readLifecycleState({
    projectDir: scope.projectDir,
    readOnly: true,
  });
  const after = await read();
  if (
    before
      ? !(after && sameFile(before.info, after.info)) ||
        before.text !== after.text
      : after
  ) {
    return uncertain();
  }
  return entries.find((entry) => entry.composeProject === project);
}

/** Bind both the controller and the helper ledger before any down hook.
 * A foreground owner's cleanup may win the controller lock. It can prove
 * success only with a vacant journal and its own finalization receipt. */
export async function selectDirectLifecycle(
  opts: DirectLifecycle,
  scope: NativeProjectRunScope,
  run: NativeProjectRun
) {
  const { composeProject } = opts;
  const selected = await readController(scope, composeProject);
  if (
    selected &&
    (run.direct?.phase === "idle" ||
      selected.projectName !== opts.projectName ||
      selected.branch !== scope.branch ||
      !selected.ownershipToken ||
      !["supervisor", "tmux"].includes(selected.backend))
  ) {
    return uncertain();
  }
  const helpers = await selectDirectHelperStop({
    composeProject,
    run: run.run,
    owner: run.owner,
    hackDir: opts.hackDir,
    helpers: opts.helpers,
  });
  const unchanged = async () => {
    if (
      !isDeepStrictEqual(selected, await readController(scope, composeProject))
    ) {
      return uncertain();
    }
  };
  const vacant = async (session: boolean) => {
    if (
      await readController(scope, composeProject, session || Boolean(selected))
    ) {
      return uncertain();
    }
  };
  return {
    pending: () => helpers?.pending() ?? false,
    mark: async (validate: Check) => {
      const check = async () => {
        await unchanged();
        await validate();
      };
      if (helpers) {
        await helpers.mark(check);
      } else {
        await check();
      }
    },
    retire: async (validate: Check) => {
      if (!selected) {
        return;
      }
      const stop = async (owned?: Check) => {
        const check = async () => {
          await unchanged();
          await validate();
          await owned?.();
        };
        await check();
        await opts.stopSession(check);
      };
      if (helpers) {
        await helpers.withCurrent(stop);
      } else {
        await stop();
      }
    },
    release: async (validate: Check) => {
      const check = async (session: boolean) => {
        await vacant(session);
        await validate();
      };
      if (helpers) {
        await helpers.release(check);
      } else {
        await check(false);
      }
    },
  };
}

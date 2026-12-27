const JOBS_PATTERN = /^--jobs=([1-9][0-9]?)$/;

/** Parse the model gate's only option. Checks run one at a time by default. */
export function parseModelJobs(args: readonly string[]): number {
  const [option, ...extra] = args;
  if (option === undefined) {
    return 1;
  }
  const match = JOBS_PATTERN.exec(option);
  if (!match || extra.length > 0) {
    throw new Error("Usage: check-tla-models.ts [--jobs=1..99]");
  }
  return Number(match[1]);
}

/**
 * Run every check with at most `jobs` at once, starting them in list order.
 * Each check receives its lane, `0 <= lane < jobs`. No two running checks share
 * one, so a lane can own files that concurrent Java processes must not share.
 *
 * The first failure aborts `controller`, which stops running checks and keeps
 * later ones from starting. The promise settles only after every started check
 * has, so the caller can remove their scratch directories.
 */
export async function runModelChecks(opts: {
  readonly checks: readonly ((lane: number) => Promise<void>)[];
  readonly jobs: number;
  readonly controller: AbortController;
}): Promise<void> {
  const { checks, controller } = opts;
  const failures: unknown[] = [];
  let next = 0;
  const run = async (lane: number) => {
    while (!controller.signal.aborted) {
      const check = checks[next];
      next += 1;
      if (!check) {
        return;
      }
      try {
        await check(lane);
      } catch (error) {
        failures.push(error);
        controller.abort();
      }
    }
  };
  await Promise.all(Array.from({ length: opts.jobs }, (_, lane) => run(lane)));
  if (failures.length > 0) {
    throw failures[0];
  }
}

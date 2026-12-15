import { HackCliError } from "./cli-result.ts";
import {
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
  dockerHelperEnvironment,
} from "./docker-helper-environment.ts";
import { markNativeComposeEngineRefusal } from "./native-compose-effect-diagnostics.ts";
import {
  NativeComposeEngineDisagreementError,
  nativeComposeCommandEngineAdmissions,
  nativeComposeDockerDirectory,
} from "./native-compose-engine-identity.ts";
import type {
  NativeComposeEngineBinding,
  NativeComposeIdentity,
} from "./native-compose-generation.ts";
import { createNativeComposeProbe } from "./native-compose-ownership.ts";
import { measureNativeComposePhase } from "./native-compose-phase-trace.ts";

const ENGINE_ID = /^[A-Za-z0-9:-]{1,128}$/;
const IDENTITY = ["info", "--format", "{{json .ID}}"] as const;
const TIMEOUT_MS = 5000;

export type NativeComposeEngine = {
  readonly binding: NativeComposeEngineBinding;
  /** Verified, resource-free stop. The store rechecks this exact predecessor
   * under the mutation lock before the new intent can change the binding. */
  readonly replaces?: {
    readonly generationId: string;
    readonly binding: NativeComposeEngineBinding;
  };
  readonly assertId: (id: string) => void;
  /** The final synchronous check before publishing the staged receipt. */
  readonly assertActive: () => void;
  readonly assertCompletion: () => Promise<void>;
  readonly assertCurrent: (options?: {
    readonly signal?: AbortSignal;
    readonly timeoutMs?: number;
  }) => Promise<void>;
};

function unverified(expired = false): never {
  const error = new HackCliError({
    code: "E_COMPOSE_FAILED",
    message: expired
      ? "The time available to verify the Docker daemon ran out. Check the project with hack ps --json on the original daemon before retrying."
      : "Could not verify the Docker daemon. Check Docker with the original client settings before retrying.",
    detail: {
      reason: expired ? "compose_engine_timeout" : "compose_engine_unverified",
    },
  });
  markNativeComposeEngineRefusal(
    error,
    expired ? "probe-timeout" : "engine-unverified"
  );
  throw error;
}

function mismatch(reason: "changed" | "disagreement" = "changed"): never {
  const error = new HackCliError({
    code: "E_RECOVERY_REQUIRED",
    message:
      reason === "disagreement"
        ? "The Docker CLI and socket report different daemons. Check the Docker context and socket. For a saved project, restore its original daemon and run hack ps --json."
        : "The Docker daemon or client selection changed. Restore the original Docker settings and daemon, then check this project with hack ps --json.",
    detail: { reason: "compose_engine_changed" },
  });
  markNativeComposeEngineRefusal(error, "engine-changed");
  throw error;
}

/** The readiness/stop observation and both publication checks share one
 * allowance for identity I/O. File retirement and user hooks have separate
 * budgets. These checks are sequential within the generation mutation. */
export function nativeComposeCompletionCheck(
  check: (budget: number) => Promise<void>,
  now: () => number = () => performance.now()
) {
  let remaining = TIMEOUT_MS;
  return async () => {
    if (remaining < 1) {
      return unverified(true);
    }
    const started = now();
    try {
      await check(Math.floor(remaining));
    } finally {
      remaining -= now() - started;
    }
    if (remaining <= 0) {
      unverified(true);
    }
  };
}

async function daemonId(
  signal: AbortSignal,
  environment: Record<string, string>,
  deadline: number
): Promise<string> {
  try {
    const remaining = deadline - Date.now();
    const probe = createNativeComposeProbe({
      signal,
      timeoutMs: remaining,
      transport: environment,
    });
    const text = await nativeComposeCommandEngineAdmissions.identity({
      cli: () => probe(IDENTITY),
      requireAgreement: true,
      signal,
      timeoutMs: remaining,
      environment,
    });
    const id: unknown = JSON.parse(text);
    if (typeof id === "string" && ENGINE_ID.test(id) && id !== "null") {
      return id;
    }
  } catch (error) {
    if (error instanceof NativeComposeEngineDisagreementError) {
      return mismatch("disagreement");
    }
    // Never include transport errors or the daemon's response in diagnostics.
  }
  return unverified(!signal.aborted && Date.now() >= deadline);
}

/** Bind both sides of each bounded daemon observation to the same selection.
 * Neither a stable socket name nor an empty inventory identifies a daemon.
 * The private receipt holds only fingerprints keyed by the instance owner. */
export async function selectNativeComposeEngine(opts: {
  readonly identity: NativeComposeIdentity;
  readonly expected: NativeComposeEngineBinding | null;
  readonly signal: AbortSignal;
}): Promise<NativeComposeEngine> {
  const { checkoutRoot: cwd, ownerToken: launchId } = opts.identity;
  const fingerprint = (id: string) =>
    dockerDaemonIdentityFingerprint(id, launchId);
  const selection = (env: Record<string, string>) =>
    dockerEngineSelectionFingerprint({ cwd, launchId, env });
  const read = async (
    expected: NativeComposeEngineBinding | null,
    signal: AbortSignal,
    timeoutMs: number
  ) => {
    // Storage exclusions use a monotonic clock with fractional milliseconds.
    // Round down so a transport timeout can never extend the phase.
    const budget = Math.floor(Math.min(TIMEOUT_MS, timeoutMs));
    if (signal.aborted || !Number.isSafeInteger(budget)) {
      return unverified();
    }
    if (budget <= 0) {
      return unverified(true);
    }
    const deadline = Date.now() + budget;
    const environment = dockerHelperEnvironment();
    const before = await selection(environment);
    if (expected && before !== expected.selection) {
      return mismatch();
    }
    const daemon = fingerprint(await daemonId(signal, environment, deadline));
    if (
      (expected && expected.daemon !== daemon) ||
      before !== (await selection(dockerHelperEnvironment()))
    ) {
      return mismatch();
    }
    if (signal.aborted || Date.now() >= deadline) {
      return unverified(!signal.aborted);
    }
    return Object.freeze({ daemon, selection: before });
  };
  const observe = (
    expected: NativeComposeEngineBinding | null,
    signal: AbortSignal,
    timeoutMs: number
  ) =>
    measureNativeComposePhase("engine.identity", () =>
      nativeComposeDockerDirectory.run(cwd, () =>
        read(expected, signal, timeoutMs)
      )
    );
  const binding = await observe(opts.expected, opts.signal, TIMEOUT_MS);
  const confirm = nativeComposeCompletionCheck(async (budget) => {
    await observe(binding, opts.signal, budget);
  });
  return Object.freeze({
    binding,
    assertActive() {
      if (opts.signal.aborted) {
        unverified();
      }
    },
    assertId(id: string) {
      if (binding.daemon !== fingerprint(id)) {
        mismatch();
      }
    },
    assertCompletion: confirm,
    async assertCurrent({ signal = opts.signal, timeoutMs = TIMEOUT_MS } = {}) {
      await observe(binding, signal, timeoutMs);
    },
  });
}

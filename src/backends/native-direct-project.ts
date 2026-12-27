/** The only wire between installed project commands and direct VM enrollment.
 * The checkout's existing native run record identifies the native home, project
 * and branch. A stopped VM keeps the record and all volume ownership. */
import { dirname, join, relative } from "node:path";
import { z } from "zod";
import { ClosedCliError } from "../lib/cli-result.ts";
import { nativeImagePolicyArgs } from "./native-image-policy.ts";
import type { NativeBuildRequest } from "./native-project-builds.ts";
import {
  type NativeProjectInput,
  selectActiveNativeProjectInput,
} from "./native-project-input.ts";
import type { NativeProjectReview } from "./native-project-review.ts";
import type {
  NativeProjectRun,
  NativeProjectRunScope,
} from "./native-project-run.ts";
import {
  invokeNativeRuntime,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import {
  nativeRuntimeFirstRun,
  nativeRuntimeIsSetUp,
} from "./native-runtime-setup-state.ts";

export interface DirectContext {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly signal?: AbortSignal;
}

export function directRefused() {
  return new ClosedCliError(
    "The direct VM did not confirm the selected project or boot. Check hack ps and the original native home before retrying."
  );
}

export async function directProjectAvailable(runtime: NativeRuntimeSelection) {
  if (process.platform !== "darwin" || process.arch !== "arm64") {
    return false;
  }
  const dir = dirname(runtime.binary);
  // Source-only and older installations without the direct helpers retain
  // the existing pool path. A recorded direct project never changes runtime.
  const helpers = ["hack-vmm", "hack-image-store", "hack-vm-agent"];
  const present = await Promise.all(
    helpers.map((name) => Bun.file(join(dir, name)).exists())
  );
  return present.every(Boolean);
}

/** Creating an empty home is safe only for a checkout with no prior native
 * state. A missing or moved home for a retained run needs its original data. */
export async function prepareDirectHome(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly invoke?: typeof invokeNativeRuntime;
}) {
  const { runtime, projectRoot, projectDir } = opts;
  if (
    !(
      (await nativeRuntimeIsSetUp(runtime.home)) ||
      (await nativeRuntimeFirstRun({
        home: runtime.home,
        projectRoot,
        projectDir,
      }))
    )
  ) {
    throw directRefused();
  }
  const result = await (opts.invoke ?? invokeNativeRuntime)({
    runtime,
    cwd: projectRoot,
    args: ["direct-vmm", "prepare-home", "--json"],
    timeoutMs: 30_000,
  });
  if (!z.object({ prepared: z.literal(true) }).safeParse(result).success) {
    throw directRefused();
  }
  return true;
}

const name = z.string().regex(/^[a-zA-Z0-9_-]{1,64}$/);
export function isDirectServiceName(service: string) {
  return name.safeParse(service).success;
}
const port = z.int().min(1).max(65_535);
const container = z.object({
  id: name,
  pid: z.uint32(),
  state: z.enum(["running", "exited", "frozen"]),
  exit_code: z.int32(),
  memory_current_bytes: z.int().nonnegative(),
});
const status = z.object({
  phase: z.enum(["idle", "starting", "running", "stopping"]),
  boot: z.guid().nullable(),
  plan: z
    .string()
    .regex(/^[a-f0-9]{64}$/)
    .nullable(),
  running: z.boolean(),
  ready: z.boolean(),
  services: z.array(name).max(32),
  completed: z.array(name).max(32),
  containers: z.array(container).max(32),
  forwards: z
    .array(
      z.object({
        service_id: name,
        guest_port: port,
        host_port: port,
        published: z.boolean(),
      })
    )
    .max(64),
  routes: z
    .array(
      z.object({
        service: name,
        hostname: z.string().min(1).max(253).refine(validHostname),
        target: port,
        port,
      })
    )
    .max(256),
  graceful: z.boolean().optional(),
  // A bad advisory must never turn a confirmed stop into a failed request.
  killTimeouts: z
    .array(z.object({ service: name, waitMs: z.int().positive() }))
    .max(32)
    .catch([])
    .optional(),
});

export type DirectStatus = z.infer<typeof status>;
const CONTROL = /\p{Cc}/u;
function validHostname(value: string) {
  return !CONTROL.test(value) && Buffer.byteLength(value) <= 253;
}
export type DirectInput = {
  readonly builds?: Readonly<
    Record<
      string,
      NativeBuildRequest & {
        readonly policy: "missing" | "rebuild";
      }
    >
  >;
  readonly review: NativeProjectReview;
  readonly composeFile: string;
  readonly input: NativeProjectInput;
  readonly sharedSource: boolean;
  readonly https: boolean;
  readonly imageTagMode?: "refresh" | "offline";
};
type Selection = {
  readonly run: NativeProjectRun;
  readonly input?: DirectInput;
  readonly service?: string;
  readonly tail?: number;
  readonly argv?: readonly string[];
  readonly environment?: Readonly<Record<string, string>>;
  readonly workdir?: string;
  readonly timeoutMs?: number;
};
type Action =
  | "check"
  | "enroll"
  | "up"
  | "restart"
  | "ps"
  | "exec"
  | "logs"
  | "down";

function privateInput(
  ctx: DirectContext,
  run: NativeProjectRun,
  input: DirectInput
) {
  const { review } = input;
  const index = review.projectArgs.indexOf("--normalized-file");
  const file = review.projectArgs[index + 1];
  if (
    index < 0 ||
    !file ||
    run.namespace !== review.namespace ||
    (run.direct?.phase !== "running" && run.planId !== review.planId)
  ) {
    throw directRefused();
  }
  const active = selectActiveNativeProjectInput({
    input: input.input,
    reviewedPlan: review.report.plan,
  });
  return {
    compose_file: relative(ctx.scope.projectRoot, input.composeFile),
    normalized_file: file,
    original: input.input.originalSha256,
    plan: review.planId,
    profiles: run.profiles ?? [],
    shared_source: input.sharedSource,
    https: input.https,
    environment: active.managedEnvironment,
    builds: input.builds,
  };
}

async function request(ctx: DirectContext, action: Action, opts: Selection) {
  const { run, input } = opts;
  if (!run.direct || ctx.runtime.home !== ctx.scope.nativeHome) {
    throw directRefused();
  }
  const timeout = opts.timeoutMs ?? 30_000;
  const payload = Buffer.from(
    JSON.stringify({
      scope: {
        project: ctx.scope.projectRoot,
        namespace: run.namespace,
        branch: ctx.scope.branch,
        owner: run.owner,
        run: run.run,
      },
      boot: run.direct.boot,
      timeout_ms: timeout,
      input: input && privateInput(ctx, run, input),
      service: opts.service,
      argv: opts.argv,
      environment: opts.environment,
      workdir: opts.workdir,
      tail: opts.tail,
    })
  );
  try {
    return await (ctx.invoke ?? invokeNativeRuntime)({
      runtime: ctx.runtime,
      cwd: ctx.scope.projectRoot,
      args: [
        "direct-vmm",
        "project",
        action,
        "--json",
        ...(input ? nativeImagePolicyArgs() : []),
        ...(input?.imageTagMode
          ? ["--image-tag-mode", input.imageTagMode]
          : []),
      ],
      privateInput: payload,
      timeoutMs: timeout + 10_000,
      signal: ctx.signal,
      processGroup: "own",
    });
  } finally {
    payload.fill(0);
  }
}

export async function selectDirect(ctx: DirectContext, opts: Selection) {
  if (opts.input?.builds) {
    // Older runtimes reject unknown input fields. The original, read-only
    // check rejects local image IDs, so probe using only the known fields.
    const probe = await request(ctx, "check", {
      ...opts,
      input: { ...opts.input, builds: undefined },
    });
    const capability = z
      .strictObject({
        eligible: z.literal(false),
        oci_builds: z.literal(true).optional(),
      })
      .safeParse(probe);
    if (!capability.success) {
      throw directRefused();
    }
    if (!capability.data.oci_builds) {
      return false;
    }
  }
  const value = await request(ctx, "check", opts);
  const parsed = z.strictObject({ eligible: z.boolean() }).safeParse(value);
  if (!parsed.success) {
    throw directRefused();
  }
  return parsed.data.eligible;
}

export async function enrollDirect(ctx: DirectContext, opts: Selection) {
  const value = await request(ctx, "enroll", opts);
  if (!z.object({ enrolled: z.literal(true) }).safeParse(value).success) {
    throw directRefused();
  }
}

/** A duplicate row would silently replace its predecessor during projection. */
function validServiceRows(observed: DirectStatus) {
  const members = new Set(observed.services);
  const { completed, containers, forwards } = observed;
  return !(
    members.size !== observed.services.length ||
    new Set(completed).size !== completed.length ||
    new Set(containers.map((c) => c.id)).size !== containers.length ||
    new Set(forwards.map((f) => f.host_port)).size !== forwards.length ||
    new Set(forwards.map((f) => `${f.service_id}:${f.guest_port}`)).size !==
      forwards.length ||
    observed.completed.some((service) => !members.has(service)) ||
    observed.containers.some((service) => !members.has(service.id)) ||
    observed.forwards.some((forward) => !members.has(forward.service_id)) ||
    observed.routes.some(
      (route) =>
        !observed.forwards.some(
          (f) =>
            f.service_id === route.service &&
            f.host_port === route.port &&
            f.guest_port === route.target
        )
    )
  );
}

export async function directStatus(
  ctx: DirectContext,
  action: "up" | "ps" | "restart" | "down",
  opts: Selection
) {
  const parsed = status.safeParse(await request(ctx, action, opts));
  if (!parsed.success) {
    throw directRefused();
  }
  const observed = parsed.data;
  const boot = opts.run.direct?.boot;
  const active = observed.phase === "running";
  const provisional =
    observed.phase === "starting" && opts.run.direct?.phase === "starting";
  if (
    !validServiceRows(observed) ||
    (observed.ready && !(observed.running && (observed.boot || provisional))) ||
    (observed.phase === "idle" &&
      (observed.running || observed.boot !== null)) ||
    (active && (observed.plan !== opts.run.planId || !observed.boot)) ||
    (observed.phase !== "idle" && boot && boot !== observed.boot) ||
    (action === "down" && observed.phase !== "idle") ||
    ((action === "up" || action === "restart") && !(active && observed.ready))
  ) {
    throw directRefused();
  }
  return observed;
}

const logs = z.object({
  services: z
    .array(
      z.object({
        service: name,
        // The VM replaces an invalid UTF-8 byte with at most three bytes.
        stdout: z.string().refine(validLogBytes),
        stderr: z.string().refine(validLogBytes),
        stdout_truncated: z.boolean(),
        stderr_truncated: z.boolean(),
        stdout_dropped_bytes: z.int().nonnegative(),
        stderr_dropped_bytes: z.int().nonnegative(),
      })
    )
    .max(32),
});

function validLogBytes(text: string) {
  return Buffer.byteLength(text) <= 3 * 61_440;
}

export async function directLogs(ctx: DirectContext, opts: Selection) {
  const result = logs.safeParse(await request(ctx, "logs", opts));
  if (!result.success) {
    throw directRefused();
  }
  const services = result.data.services;
  if (
    (opts.service &&
      (services.length !== 1 || services[0]?.service !== opts.service)) ||
    new Set(services.map((s) => s.service)).size !== services.length ||
    services.some(
      (s) =>
        !Number.isSafeInteger(s.stdout_dropped_bytes + s.stderr_dropped_bytes)
    )
  ) {
    throw directRefused();
  }
  return services;
}

// stack_exec_from_stdin reserves frame overhead and a lookahead byte per stream.
const bytes = z.array(z.int().min(0).max(255)).max((61_440 - 1024) / 2 - 1);
const exec = z.object({
  service: name,
  exit_code: z.int().min(-127).max(255),
  stdout_bytes: bytes,
  stderr_bytes: bytes,
  truncated: z.boolean(),
});

export async function directExec(ctx: DirectContext, opts: Selection) {
  const result = exec.safeParse(await request(ctx, "exec", opts));
  if (!result.success || result.data.service !== opts.service) {
    throw directRefused();
  }
  return {
    exitCode:
      result.data.exit_code < 0
        ? 128 - result.data.exit_code
        : result.data.exit_code,
    stdout: Buffer.from(result.data.stdout_bytes),
    stderr: Buffer.from(result.data.stderr_bytes),
    truncated: result.data.truncated,
  };
}

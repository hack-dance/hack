#!/usr/bin/env bun

import {
  LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT,
  LIFECYCLE_SUPERVISOR_VERSION,
} from "./src/lib/lifecycle-supervisor-handshake.ts";
import {
  finishNativeCpuDiagnostics,
  initializeNativeCpuDiagnostics,
} from "./src/lib/native-cpu-diagnostics.ts";
import {
  NATIVE_DETACHED_OWNER_ARGUMENT,
  runNativeDetachedOwner,
} from "./src/lib/native-detached-up.ts";
import {
  runTtySupervisor,
  TTY_SUPERVISOR_ARGUMENT,
} from "./src/lib/tty-supervisor.ts";

if (process.env.HACK_CANDIDATE_LEASE_FD !== undefined) {
  const lease = process.env.HACK_CANDIDATE_LEASE_FD;
  Reflect.deleteProperty(process.env, "HACK_CANDIDATE_LEASE_FD");
  const { retainCandidateLease } = await import("./src/lib/candidate-lease.ts");
  if (!retainCandidateLease(lease)) {
    process.stderr.write("Could not retain the candidate launch lock.\n");
    process.exit(1);
  }
}

if (Bun.argv[2] === NATIVE_DETACHED_OWNER_ARGUMENT) {
  process.exit(
    await runNativeDetachedOwner({
      args: Bun.argv.slice(3),
      run: async (args) => {
        const { runCli } = await import("./packages/cli/index.ts");
        return await runCli(args);
      },
    })
  );
}

if (Bun.argv[2] === LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT) {
  process.stdout.write(`${LIFECYCLE_SUPERVISOR_VERSION}\n`);
  process.exit(0);
}

if (Bun.argv[2] === TTY_SUPERVISOR_ARGUMENT && process.send) {
  process.exit(await runTtySupervisor());
}
if (Bun.argv[2] === "--internal-mux-environment") {
  if (!Bun.argv[3] || Bun.argv[4] !== "--") {
    process.exit(2);
  }
  const { runMuxEnvironment } = await import(
    "./src/mux/private-environment.ts"
  );
  try {
    process.exit(await runMuxEnvironment(Bun.argv[3], Bun.argv.slice(5)));
  } catch {
    process.stderr.write(
      "Private mux environment delivery refused; values omitted.\n"
    );
    process.exit(1);
  }
}
if (Bun.argv[2] === "--internal-lifecycle-process-client") {
  if (Bun.argv.length !== 4 || !Bun.argv[3]) {
    process.exit(2);
  }
  const { runLifecycleProcessClient } = await import(
    "./src/lib/lifecycle-process-delivery.ts"
  );
  try {
    process.exit(await runLifecycleProcessClient(Bun.argv[3]));
  } catch {
    process.stderr.write(
      "Lifecycle process delivery refused; values omitted.\n"
    );
    process.exit(1);
  }
}
if (Bun.argv[2] === "--internal-background-command-supervisor") {
  if (Bun.argv.length !== 4 || !Bun.argv[3]) {
    process.exit(2);
  }
  const { runBackgroundSupervisor } = await import(
    "./src/lib/background-command/supervisor.ts"
  );
  process.exit(await runBackgroundSupervisor({ commandId: Bun.argv[3] }));
}
if (Bun.argv[2] === "--internal-native-https-owner") {
  if (Bun.argv.length !== 4 || !Bun.argv[3]) {
    process.exit(2);
  }
  const { runNativeHttpsOwner } = await import(
    "./src/backends/native-https-owner.ts"
  );
  process.exit(await runNativeHttpsOwner({ configurationPath: Bun.argv[3] }));
}
initializeNativeCpuDiagnostics();
try {
  const { runCli } = await import("./packages/cli/index.ts");
  process.exitCode = await runCli(Bun.argv.slice(2));
} finally {
  finishNativeCpuDiagnostics(
    typeof process.exitCode === "number" ? process.exitCode : undefined
  );
}
// The command is done: exit once registered holds settle and output is
// flushed, instead of waiting for the event loop to empty. A forgotten timer
// or handle, or a keychain call that missed its deadline and cannot be
// canceled, would otherwise keep the prompt (see src/lib/process-exit.ts).
const { exitWhenDone } = await import("./src/lib/process-exit.ts");
await exitWhenDone(typeof process.exitCode === "number" ? process.exitCode : 1);

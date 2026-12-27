#!/usr/bin/env bun
import { execFile } from "node:child_process";
import { cp, mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import {
  type ModelCheck,
  parseModelJobs,
  runModelPlan,
} from "./lib/tla-model-pool.ts";
import {
  verifyAdmissionModelResult,
  verifyBalloonReuseModelResult,
  verifyRestoreHistoryModelResult,
} from "./lib/tla-result.ts";
import {
  runtimeModelControlConfig,
  runtimeModels,
} from "./lib/tla-runtime-models.ts";

const expectedSha =
  "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88";
const jarPath = process.env.TLA2TOOLS_JAR;
if (!jarPath) {
  throw new Error(
    "Set TLA2TOOLS_JAR to the pinned TLA+ 1.7.4 jar; see tests/models/tla/README.md."
  );
}
const jar = resolve(jarPath);
const bytes = await Bun.file(jar).arrayBuffer();
if (
  new Bun.CryptoHasher("sha256").update(bytes).digest("hex") !== expectedSha
) {
  throw new Error("TLA+ jar checksum differs from the pinned tool.");
}
const models = [
  ...runtimeModels,
  {
    name: "restore-history",
    module: "RestoreHistory",
    verify: verifyRestoreHistoryModelResult,
  },
  {
    name: "graph-admission",
    module: "Admission",
    verify: verifyAdmissionModelResult,
  },
  {
    name: "balloon-reuse",
    module: "BalloonReuse",
    verify: verifyBalloonReuseModelResult,
  },
];
const jobs = parseModelJobs(process.argv.slice(2));
const scratch = await mkdtemp(resolve(tmpdir(), "hack-tla-"));
const controller = new AbortController();
// TLC unpacks its standard modules here, so running checks cannot share one.
const javaTmp = (lane: number) => resolve(scratch, `java-${lane}`);
const onInterrupt = () => {
  process.exitCode = 130;
  controller.abort();
};
const onTerminate = () => {
  process.exitCode = 143;
  controller.abort();
};
process.once("SIGINT", onInterrupt);
process.once("SIGTERM", onTerminate);
try {
  for (let lane = 0; lane < jobs; lane += 1) {
    await mkdir(javaTmp(lane), { mode: 0o700 });
  }
  await runModels();
} finally {
  await rm(scratch, { recursive: true, force: true });
  process.removeListener("SIGINT", onInterrupt);
  process.removeListener("SIGTERM", onTerminate);
}

/**
 * The checks of one model: its positive and its negative configuration, then
 * its named controls. Negative controls run with one TLC worker.
 */
function controlsOf(model: (typeof models)[number]) {
  return [
    { name: "positive", negative: false, verify: model.verify },
    {
      name: "negative",
      negative: true,
      verify: model.verify,
      workers: "negativeWorkers" in model ? model.negativeWorkers : undefined,
    },
    ...("additionalControls" in model ? (model.additionalControls ?? []) : []),
  ];
}

async function runModels() {
  const checks: ModelCheck[] = [];
  for (const model of models) {
    const source = resolve(import.meta.dir, "../tests/models/tla", model.name);
    const directory = resolve(scratch, model.name, "source");
    await cp(source, directory, { recursive: true });
    for (const control of controlsOf(model)) {
      checks.push({
        model: model.name,
        control: control.name,
        run: (lane) => checkControl({ model, control, directory, lane }),
      });
    }
  }
  await runModelPlan({ checks, jobs, controller });
}

async function checkControl(opts: {
  readonly model: (typeof models)[number];
  readonly control: ReturnType<typeof controlsOf>[number];
  readonly directory: string;
  readonly lane: number;
}) {
  const { model, control, directory, lane } = opts;
  const { negative, name } = control;
  const module =
    "module" in control && typeof control.module === "string"
      ? control.module
      : negative && "negativeModule" in model
        ? (model.negativeModule ?? model.module)
        : model.module;
  const result = await runJava(
    process.env.JAVA_BIN ?? "java",
    [
      "-Xmx512m",
      `-Djava.io.tmpdir=${javaTmp(lane)}`,
      "-cp",
      jar,
      "tlc2.TLC",
      "-workers",
      // One worker makes breadth-first search report the same counterexample
      // on every run. Two workers can report another one on a busy host.
      String(("workers" in control && control.workers) || (negative ? 1 : 2)),
      "-metadir",
      // Apart from the copied source: a control may itself be named "source".
      resolve(scratch, model.name, "meta", name),
      "-config",
      resolve(directory, runtimeModelControlConfig(name)),
      resolve(directory, `${module}.tla`),
    ],
    {
      cwd: directory,
      encoding: "utf8",
      timeout: 120_000,
      maxBuffer: 1024 * 1024,
      signal: controller.signal,
      killSignal: "SIGKILL",
    }
  );
  // Another check failed or the gate was interrupted: this result is moot.
  if (controller.signal.aborted) {
    return;
  }
  const output = `${result.stdout ?? ""}\n${result.stderr ?? ""}`;
  if (
    result.error ||
    !control.verify({ negative, exitCode: result.status, output })
  ) {
    process.stderr.write(output);
    throw new Error(
      `${model.name} ${name} control failed (${result.error?.message ?? result.status}).`
    );
  }
  process.stdout.write(`${model.name} ${name}: verified\n`);
}

type JavaResult = {
  readonly status: number | null;
  readonly stdout: string;
  readonly stderr: string;
  readonly error?: Error;
};

/** Wait for Java to close before removing its private standard modules. */
function runJava(
  command: string,
  args: string[],
  options: Parameters<typeof execFile>[2]
): Promise<JavaResult> {
  return new Promise((resolveResult) => {
    let result: JavaResult | undefined;
    const child = execFile(command, args, options, (error, stdout, stderr) => {
      result = {
        status: error
          ? typeof error.code === "number"
            ? error.code
            : null
          : 0,
        stdout: String(stdout),
        stderr: String(stderr),
        error: error && typeof error.code !== "number" ? error : undefined,
      };
    });
    child.once("close", () =>
      resolveResult(
        result ?? {
          status: null,
          stdout: "",
          stderr: "",
          error: new Error("Java closed without a result"),
        }
      )
    );
  });
}

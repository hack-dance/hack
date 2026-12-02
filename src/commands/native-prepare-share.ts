import { realpath } from "node:fs/promises";
import { resolve } from "node:path";
import { nativePlatformRefusal } from "../backends/native-beta.ts";
import { resolveNativeHostSettings } from "../backends/native-project-settings.ts";
import { prepareNativeProjectShare } from "../backends/native-project-source-preflight.ts";
import { resolveNativeSetupSelection } from "../backends/native-runtime-client.ts";
import { defineCommand, withHandler } from "../cli/command.ts";
import { optJson, optPath } from "../cli/options.ts";
import { emitCliResult, HackCliError } from "../lib/cli-result.ts";
import { resolveComposeProjectName } from "../lib/compose-project-name.ts";
import { MACHINE_SCHEMAS, machineSuccess } from "../lib/machine-output.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import { findProjectContext, readProjectConfig } from "../lib/project.ts";

const spec = defineCommand({
  name: "prepare-share",
  summary: "Prepare a project folder for the native pool's next boot",
  description:
    "Add this checkout's granted source share to an existing development pool without starting its services. Stops a running pool only if it is idle and the share is missing. Run once per additional folder before starting the projects together.",
  group: "Global",
  options: [optPath, optJson],
  positionals: [],
  subcommands: [],
} as const);

export const nativePrepareShare = withHandler(spec, async ({ ctx, args }) => {
  const project = await findProjectContext(
    resolve(ctx.cwd, args.options.path ?? ".")
  );
  if (!project) {
    throw new MissingProjectContextError();
  }
  const platform = nativePlatformRefusal({
    platform: process.platform,
    arch: process.arch,
    env: process.env,
  });
  if (platform) {
    throw new HackCliError({
      code: "E_UNSUPPORTED_PLATFORM",
      message: platform,
    });
  }
  const projectRoot = await realpath(project.projectRoot);
  const cfg = await readProjectConfig(project);
  const projectName = await resolveComposeProjectName({ project, cfg });
  const settings = await resolveNativeHostSettings({
    projectRoot,
    projectName,
    env: process.env,
  });
  if (!settings.sharedSource) {
    throw new HackCliError({
      code: "E_PERMISSION",
      message:
        "Sharing this checkout includes ignored files. Grant sharedSource in its native machine settings or set HACK_NATIVE_SHARED_SOURCE=1 for this command.",
    });
  }
  const stoppedIdlePool = await prepareNativeProjectShare({
    runtime: resolveNativeSetupSelection(),
    projectRoot,
  });
  if (args.options.json) {
    emitCliResult({
      result: machineSuccess({
        schema: MACHINE_SCHEMAS.nativePrepareShare,
        data: {
          project_root: projectRoot,
          share_prepared: true,
          stopped_idle_pool: stoppedIdlePool,
        },
      }),
    });
  } else {
    if (stoppedIdlePool) {
      process.stdout.write(
        "Stopped the idle native pool to add this folder.\n"
      );
    }
    process.stdout.write(
      "This project's folder is in the native pool's share set.\n"
    );
  }
  return 0;
});

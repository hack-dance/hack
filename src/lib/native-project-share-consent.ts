import { randomUUID } from "node:crypto";
import {
  link,
  lstat,
  mkdir,
  realpath,
  unlink,
  writeFile,
} from "node:fs/promises";
import { join } from "node:path";
import {
  nativeMachineSettingsDirectory,
  resolveNativeHostSettings,
} from "../backends/native-project-settings.ts";
import { resolveComposeProjectName } from "./compose-project-name.ts";
import { isRecord } from "./guards.ts";
import { confirmSafe } from "./interactivity.ts";
import { findProjectContext, readProjectConfig } from "./project.ts";

/** Interactive native setup can grant the checkout that contains the caller. */
export async function offerNativeProjectShare(
  cwd: string,
  options: {
    readonly env?: NodeJS.ProcessEnv;
    readonly confirm?: typeof confirmSafe;
  } = {}
): Promise<void> {
  const project = await findProjectContext(cwd).catch(() => null);
  if (!project) {
    return;
  }
  const env = options.env ?? process.env;
  const projectRoot = await realpath(project.projectRoot);
  const cfg = await readProjectConfig(project);
  const projectName = await resolveComposeProjectName({ project, cfg });
  const selection = { projectRoot, projectName, env };
  const directory = nativeMachineSettingsDirectory(selection);
  if (!directory || env.HACK_NATIVE_SHARED_SOURCE !== undefined) {
    return;
  }
  const file = join(directory, "settings.json");
  try {
    await lstat(file);
    return;
  } catch (error) {
    if (!(isRecord(error) && error.code === "ENOENT")) {
      throw error;
    }
  }
  if (
    !(await (options.confirm ?? confirmSafe)({
      message: `Share ${JSON.stringify(projectRoot)} with the native VM, including ignored files? This writes a grant for this checkout in ${JSON.stringify(file)}.`,
      initialValue: false,
      nonInteractive: "decline",
    }))
  ) {
    return;
  }
  await mkdir(directory, { recursive: true, mode: 0o700 });
  // Use the reader's ownership, permission and outside-project checks before publishing.
  await resolveNativeHostSettings(selection);
  const temporary = join(directory, `.grant-${randomUUID()}`);
  const settings = {
    version: 1,
    projectRoots: [projectRoot],
    sharedSource: true,
  };
  await writeFile(temporary, `${JSON.stringify(settings, null, 2)}\n`, {
    mode: 0o600,
    flag: "wx",
  });
  try {
    await link(temporary, file);
  } catch (error) {
    if (!(isRecord(error) && error.code === "EEXIST")) {
      throw error;
    }
  } finally {
    await unlink(temporary);
  }
}

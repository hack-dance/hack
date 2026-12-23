import { lstat } from "node:fs/promises";
import type { NativeAuthoredProjectRunScope } from "../../src/backends/native-authored-project-run.ts";

/** Match the Rust writer's u64 directory identities without rounding through Number. */
export async function authoredDirectEncoder(
  scope: NativeAuthoredProjectRunScope
) {
  const id = async (path: string) => {
    const { dev, ino } = await lstat(path, { bigint: true });
    return `{"dev":${dev},"ino":${ino}}`;
  };
  const { projectRoot, projectDir, nativeHome, branch } = scope;
  const prefix = JSON.stringify({
    projectRoot,
    projectDir,
    nativeHome,
    branch,
  }).slice(0, -1);
  const identity = `${prefix},"rootIdentity":${await id(projectRoot)},"dirIdentity":${await id(projectDir)},"homeIdentity":${await id(nativeHome)},"authored":true}`;
  return (selected: unknown) =>
    `{"version":1,"scope":${identity},"run":${JSON.stringify(selected)}}\n`;
}

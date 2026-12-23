import { lstatSync } from "node:fs";
import { basename, dirname, join } from "node:path";

/** The public entry point of this exact installation. Only the compiled
 * compatibility process has an alternate executable. Never select a different
 * installation through PATH, a project directory or an environment variable. */
export function cliExecutable(executable = process.execPath): string {
  if (basename(executable) !== "hack-cli-compat") {
    return executable;
  }
  const directory = dirname(executable);
  // Installed candidates always have their own launcher. A standalone slim
  // install has a shell wrapper called hack and a Rust executable called hack-real.
  if (regular(join(directory, "hack-v5"))) {
    return join(directory, "hack-cli");
  }
  return join(directory, "hack");
}

function regular(path: string): boolean {
  try {
    return lstatSync(path).isFile();
  } catch {
    return false;
  }
}

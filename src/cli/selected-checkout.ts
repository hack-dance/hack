import { AsyncLocalStorage } from "node:async_hooks";
import { isAbsolute } from "node:path";
import {
  HACK_PROJECT_DIR_LEGACY,
  HACK_PROJECT_DIR_PRIMARY,
} from "../constants.ts";
import { normalizeProjectName } from "../lib/project-name.ts";
import type { RegisteredProject } from "../lib/projects-registry.ts";
import { CliUsageError } from "./command.ts";

export type SelectedRegistration = {
  readonly name: string;
  readonly project: RegisteredProject;
  readonly missingFrom: "compose" | "native";
};

type OwnerCheckout = {
  readonly name: string;
  readonly project: Pick<RegisteredProject, "repoRoot" | "projectDirName">;
};

// Only a managed command switching to a home without this name borrows a
// checkout. The detached owner needs its exact location, never login policy.
export const selectedRegistration = new AsyncLocalStorage<
  SelectedRegistration | OwnerCheckout
>();

const OWNER_CHECKOUT = "--internal-native-owner-checkout";

/**
 * The owner re-executes the same command in a different process. A public
 * --path would re-run ancestor discovery and could pick a different project
 * if the original disappeared, or .hack instead of a registered .dev.
 */
export function ownerCheckoutArgs(args: string[]): string[] {
  const selected = selectedRegistration.getStore();
  if (
    !(
      selected &&
      "missingFrom" in selected &&
      selected.missingFrom === "native"
    )
  ) {
    return args;
  }
  const { repoRoot, projectDirName } = selected.project;
  if (ownerProjectName(args) !== selected.name) {
    throw new CliUsageError(
      "Detached owner project does not match the selected checkout."
    );
  }
  return [OWNER_CHECKOUT, repoRoot, projectDirName, ...args];
}

// nativeDetachedOwnerArgs emits the selector immediately after up/restart,
// before any service names. Never interpret a positional as a selector.
function ownerProjectName(args: readonly string[]) {
  const [action, selector] = args;
  return (action === "up" || action === "restart") &&
    selector?.startsWith("--project=")
    ? normalizeProjectName(selector.slice("--project=".length))
    : null;
}

/** Only the private, IPC-connected owner consumes the prefix, before CLI parsing. */
export function runWithOwnerCheckout(
  args: string[],
  run: (argv: string[]) => Promise<number>
) {
  if (args[0] !== OWNER_CHECKOUT) {
    return run(args);
  }
  const [, repoRoot, projectDirName, ...argv] = args;
  const name = ownerProjectName(argv);
  if (
    !(
      name &&
      repoRoot &&
      isAbsolute(repoRoot) &&
      (projectDirName === HACK_PROJECT_DIR_PRIMARY ||
        projectDirName === HACK_PROJECT_DIR_LEGACY)
    )
  ) {
    throw new CliUsageError("Invalid detached owner checkout.");
  }
  return selectedRegistration.run(
    { name, project: { repoRoot, projectDirName } },
    () => run(argv)
  );
}

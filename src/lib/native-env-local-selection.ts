import { resolve } from "node:path";
import { HackCliError } from "./cli-result.ts";
import { prepareNativeProjectSelection } from "./native-project-validation.ts";
import { inspectProjectInputsAtRoot } from "./project-input-selection.ts";

/**
 * The env selection a native-format project's start uses (HACK-2904): the
 * compiler's local resolution of the project file plus the primary and
 * checkout `.hack/hack.local.json`, so `hack env` reads the same overlay
 * (an explicit local `null` selects base) and the same worktree inheritance
 * as `hack up`. Null for any project that is not native-format.
 */
export type NativeEnvLocalSelection = {
  readonly overlay: string | null;
  readonly inheritLocal: boolean;
};

const selections = new Map<string, Promise<NativeEnvLocalSelection | null>>();

export function nativeEnvLocalSelection(
  projectRoot: string
): Promise<NativeEnvLocalSelection | null> {
  const root = resolve(projectRoot);
  let selected = selections.get(root);
  if (!selected) {
    selected = readNativeEnvLocalSelection(root);
    // One command reads one selection; a refusal is not kept for a retry.
    selected.catch(() => selections.delete(root));
    selections.set(root, selected);
  }
  return selected;
}

async function readNativeEnvLocalSelection(
  projectRoot: string
): Promise<NativeEnvLocalSelection | null> {
  if ((await inspectProjectInputsAtRoot({ projectRoot })).kind !== "native") {
    return null;
  }
  const prepared = await prepareNativeProjectSelection({
    startDir: projectRoot,
  });
  if (prepared.projectRoot !== projectRoot || !prepared.result.ok) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message:
        "The native project file does not validate, so its env selection is unknown. Run hack config validate.",
    });
  }
  const local = prepared.result.local_resolution;
  return { overlay: local.overlay, inheritLocal: local.inherit_local };
}

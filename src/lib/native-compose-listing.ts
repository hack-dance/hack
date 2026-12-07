import {
  expectedNativeComposeProject,
  openNativeComposeGenerationStore,
} from "./native-compose-generation.ts";
import type { RuntimeProject, RuntimeService } from "./runtime-projects.ts";

const COMPOSE_PROJECT_LABEL = "com.docker.compose.project";
const OWNER_LABEL = "io.hack.native-config.owner";
/** Where the saved store keeps a checkout's generated Compose files. */
const STORE_SEGMENT = "/.hack/.internal/native-compose/";

/**
 * The default instance of a native-format project on the Compose engine, as
 * the project listing sees it (HACK-3022).
 *
 * - `absent`: no container in the snapshot carries the instance's Compose
 *   project name, so nothing of it is running or stopped on the engine.
 * - `owned`: the containers under that name that carry the saved owner token.
 * - `unverified`: containers carry the name, but the saved store could not be
 *   read to prove they are this checkout's; their state is not reported.
 */
export type NativeComposeListingRuntime =
  | { readonly status: "absent"; readonly composeProject: string }
  | {
      readonly status: "owned";
      readonly composeProject: string;
      readonly runtime: RuntimeProject;
    }
  | { readonly status: "unverified"; readonly composeProject: string | null };

/**
 * Select a native-format project's containers from a runtime snapshot the
 * listing already read. The identity is the one `hack ps` uses: the saved
 * store's Compose project name (`hack-nc-…`) and its owner token, which every
 * container Hack starts for the instance carries as a label. A container with
 * the name and another owner is not this project's and is left out.
 *
 * Cost: one `lstat` of the checkout when no container carries the name;
 * otherwise also one read-only open of the saved store (no lock, no write).
 * It makes no engine call. Branch instances are not included.
 */
export async function nativeComposeListingRuntime(opts: {
  readonly projectRoot: string;
  readonly runtime: readonly RuntimeProject[];
  readonly openStore?: typeof openNativeComposeGenerationStore;
}): Promise<NativeComposeListingRuntime> {
  let composeProject: string;
  try {
    composeProject = await expectedNativeComposeProject({
      projectRoot: opts.projectRoot,
      instance: null,
    });
  } catch {
    return { status: "unverified", composeProject: null };
  }
  const candidate = opts.runtime.find(
    (project) => project.project === composeProject
  );
  if (!candidate) {
    return { status: "absent", composeProject };
  }
  let ownerToken: string;
  try {
    const store = await (opts.openStore ?? openNativeComposeGenerationStore)({
      projectRoot: opts.projectRoot,
      instance: null,
      mode: "saved",
    });
    try {
      if (store.identity.composeProject !== composeProject) {
        return { status: "unverified", composeProject };
      }
      ownerToken = store.identity.ownerToken;
    } finally {
      await store.close();
    }
  } catch {
    return { status: "unverified", composeProject };
  }
  const services = new Map<string, RuntimeService>();
  for (const [name, service] of candidate.services) {
    const containers = service.containers.filter(
      (container) =>
        container.labels?.[OWNER_LABEL] === ownerToken &&
        container.labels?.[COMPOSE_PROJECT_LABEL] === composeProject
    );
    if (containers.length > 0) {
      services.set(name, { service: name, containers });
    }
  }
  return {
    status: "owned",
    composeProject,
    runtime: { ...candidate, services },
  };
}

/**
 * The checkout root of a native-format project's default instance, from a
 * runtime project the engine reports, or null. Compose records the folder of
 * the generated file as the working directory; that folder is inside the
 * checkout's saved store. The root counts only when the instance's Compose
 * project name for it is the reported one, so a label that names another
 * folder is not followed.
 */
export async function nativeComposeRuntimeCheckoutRoot(
  runtime: RuntimeProject
): Promise<string | null> {
  const workingDir = runtime.workingDir ?? "";
  const index = workingDir.indexOf(STORE_SEGMENT);
  if (index <= 0 || !runtime.project.startsWith("hack-nc-")) {
    return null;
  }
  const root = workingDir.slice(0, index);
  const expected = await expectedNativeComposeProject({
    projectRoot: root,
    instance: null,
  }).catch(() => null);
  return expected === runtime.project ? root : null;
}

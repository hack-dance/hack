import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { directReady } from "../../src/backends/native-direct-observe.ts";
import { directStatus } from "../../src/backends/native-direct-project.ts";
import { loadNativeProjectRun } from "../../src/backends/native-project-run.ts";

export type ProjectEngine = "direct-vmm" | "shared-pool";

/**
 * Both project engines can run hack-vmm. Check the fixture's saved selection
 * outside the timed commands. For Direct, also confirm the boot and publisher
 * against the executor that started this project. Never print its private input.
 */
export function observeBenchmarkProject(opts: {
  readonly nativeProject: string;
  readonly nativeHome: string;
  readonly nativeTool: string;
  readonly port: number;
  readonly services: readonly string[];
  readonly initializer: string;
  readonly probe: (
    args: readonly string[],
    input: Uint8Array
  ) => Promise<unknown>;
}) {
  const scope = {
    projectRoot: opts.nativeProject,
    projectDir: join(opts.nativeProject, ".hack"),
    nativeHome: opts.nativeHome,
    branch: null,
  };
  let selected: ProjectEngine | undefined;
  return async (): Promise<ProjectEngine> => {
    const run = await loadNativeProjectRun(scope);
    if (!run) {
      throw new Error("Missing benchmark project mapping");
    }
    const engine = run.direct ? "direct-vmm" : "shared-pool";
    if (selected && engine !== selected) {
      throw new Error("The benchmark project changed engines");
    }
    if (run.direct) {
      if (run.direct.phase !== "running") {
        throw new Error("The benchmark Direct VM is not running");
      }
      const status = await directStatus(
        {
          scope,
          runtime: { binary: opts.nativeTool, home: opts.nativeHome },
          invoke: ({ args, privateInput }) => {
            if (!privateInput) {
              throw new Error("Missing benchmark status request");
            }
            return opts.probe(args, privateInput);
          },
        },
        "ps",
        { run }
      );
      const ready =
        directReady(status) &&
        status.services.length === opts.services.length + 1 &&
        status.completed.length === 1 &&
        status.completed[0] === opts.initializer &&
        opts.services.every(
          (service) =>
            status.services.includes(service) &&
            !status.completed.includes(service)
        ) &&
        status.forwards.some(
          (port) =>
            port.published &&
            port.service_id === "web" &&
            port.guest_port === 3000 &&
            port.host_port === opts.port
        );
      if (
        !(ready && isDeepStrictEqual(run, await loadNativeProjectRun(scope)))
      ) {
        throw new Error("Cannot verify the benchmark Direct VM and web port");
      }
    }
    selected = engine;
    return engine;
  };
}

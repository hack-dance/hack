import { isRecord } from "./guards.ts";
import { CommandError, exec } from "./shell.ts";

/** Ensure the network exists, accepting a concurrent creator after a failed create. */
export async function ensureGlobalDockerNetwork(
  opts: {
    readonly name: string;
    readonly subnet?: string;
    readonly gateway?: string;
  },
  run = exec
): Promise<{ readonly hasSubnet: boolean }> {
  const inspectNetwork = () =>
    run(["docker", "network", "inspect", opts.name], { stdin: "ignore" });
  const inspect = await inspectNetwork();
  if (inspect.exitCode === 0) {
    return {
      hasSubnet: !opts.subnet || networkHasSubnet(inspect.stdout, opts.subnet),
    };
  }

  const cmd = ["docker", "network", "create", opts.name];
  if (opts.subnet) {
    cmd.push("--subnet", opts.subnet);
  }
  if (opts.gateway) {
    cmd.push("--gateway", opts.gateway);
  }
  const created = await run(cmd, { stdin: "ignore" });
  if (created.exitCode === 0) {
    return { hasSubnet: Boolean(opts.subnet) };
  }

  // Docker may report a name or subnet conflict after another process creates
  // the network. Use its actual subnet and preserve create's failure if the
  // network still cannot be inspected.
  const after = await inspectNetwork().catch(() => null);
  if (after?.exitCode === 0) {
    return {
      hasSubnet: !opts.subnet || networkHasSubnet(after.stdout, opts.subnet),
    };
  }
  throw new CommandError({ cmd, ...created });
}

export function networkHasSubnet(raw: string, subnet: string): boolean {
  try {
    const parsed: unknown = JSON.parse(raw);
    return (
      Array.isArray(parsed) &&
      parsed.some(
        (item: unknown) =>
          isRecord(item) &&
          isRecord(item.IPAM) &&
          Array.isArray(item.IPAM.Config) &&
          item.IPAM.Config.some(
            (config: unknown) => isRecord(config) && config.Subnet === subnet
          )
      )
    );
  } catch {
    return false;
  }
}

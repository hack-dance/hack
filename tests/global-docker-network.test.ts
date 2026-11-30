import { expect, test } from "bun:test";
import { ensureGlobalDockerNetwork } from "../src/lib/global-docker-network.ts";
import type { ExecResult } from "../src/lib/shell.ts";

const ingress = {
  name: "hack-dev",
  subnet: "172.30.0.0/24",
  gateway: "172.30.0.1",
};
const inspect = ["docker", "network", "inspect", ingress.name];
const create = [
  "docker",
  "network",
  "create",
  ingress.name,
  "--subnet",
  ingress.subnet,
  "--gateway",
  ingress.gateway,
];
const absent = { exitCode: 1, stdout: "", stderr: "network not found" };
const conflict = { exitCode: 1, stdout: "", stderr: "pool overlaps" };

test("uses an already present ingress network without trying to create it", async () => {
  const calls: (readonly string[])[] = [];
  const result = await ensureGlobalDockerNetwork(ingress, (argv) => {
    calls.push(argv);
    return Promise.resolve({
      exitCode: 0,
      stdout: JSON.stringify([
        { IPAM: { Config: [{ Subnet: ingress.subnet }] } },
      ]),
      stderr: "",
    });
  });
  expect(result).toEqual({ hasSubnet: true });
  expect(calls).toEqual([inspect]);
});

test.each([
  [ingress.subnet, true],
  ["172.31.0.0/24", false],
] as const)("uses the actual subnet %s when another process creates the network first", async (subnet, hasSubnet) => {
  const calls: (readonly string[])[] = [];
  const responses: ExecResult[] = [
    absent,
    conflict,
    {
      exitCode: 0,
      stdout: JSON.stringify([{ IPAM: { Config: [{ Subnet: subnet }] } }]),
      stderr: "",
    },
  ];
  const result = await ensureGlobalDockerNetwork(ingress, (argv) => {
    calls.push(argv);
    const response = responses.shift();
    if (response === undefined) {
      throw new Error("unexpected Docker invocation");
    }
    return Promise.resolve(response);
  });
  expect(result).toEqual({ hasSubnet });
  expect(calls).toEqual([inspect, create, inspect]);
});

test("preserves the Docker create failure if the network still cannot be inspected", async () => {
  const calls: (readonly string[])[] = [];
  const outcome = ensureGlobalDockerNetwork(ingress, (argv) => {
    calls.push(argv);
    return Promise.resolve(argv.includes("create") ? conflict : absent);
  });
  await expect(outcome).rejects.toMatchObject({
    cmd: create,
    exitCode: 1,
    stderr: conflict.stderr,
  });
  expect(calls).toEqual([inspect, create, inspect]);
});

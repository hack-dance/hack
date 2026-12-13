import { expect, test } from "bun:test";
import {
  escapeComposeCommand,
  isLocalDockerEndpoint,
  parseProcStat,
  runBoundedCommand,
  verifyContainerProcIdentity,
} from "../scripts/bench-owned-vmm-linux.ts";

test("benchmark Compose commands preserve shell variables without interpolation", () => {
  expect(escapeComposeCommand("wait $PID; echo ${CR}; wait $!; echo $$")).toBe(
    "wait $$PID; echo $${CR}; wait $$!; echo $$$$"
  );
});

test("runBoundedCommand caps stdout size instead of buffering unbounded output", async () => {
  await expect(
    runBoundedCommand(
      ["/bin/sh", "-c", "head -c 4096 /dev/zero | tr '\\0' 'a'"],
      {
        maxStdoutBytes: 256,
        timeoutMs: 5000,
      }
    )
  ).rejects.toThrow("stdout exceeded 256 bytes");
});

test("runBoundedCommand cancels pipe drains if a descendant keeps stdout open past exit", async () => {
  const started = performance.now();
  const out = await runBoundedCommand(
    ["/bin/sh", "-c", "echo ok-child; (sleep 1) &"],
    {
      timeoutMs: 5000,
      postExitDrainMs: 100,
    }
  );
  const elapsedMs = performance.now() - started;
  expect(out).toBe("ok-child");
  expect(elapsedMs).toBeLessThan(800);
});

test("runBoundedCommand times out cleanly even if a descendant holds pipes open", async () => {
  const started = performance.now();
  await expect(
    runBoundedCommand(["/bin/sh", "-c", "(sleep 2) & sleep 2"], {
      timeoutMs: 150,
      postExitDrainMs: 50,
    })
  ).rejects.toThrow("timed out after 150ms");
  const elapsedMs = performance.now() - started;
  expect(elapsedMs).toBeLessThan(1500);
});

test("isLocalDockerEndpoint allows only default or local unix socket endpoints", () => {
  expect(isLocalDockerEndpoint("")).toBe(true);
  expect(isLocalDockerEndpoint("unix:///var/run/docker.sock")).toBe(true);
  expect(isLocalDockerEndpoint("tcp://10.0.0.5:2375")).toBe(false);
  expect(isLocalDockerEndpoint("ssh://user@remote")).toBe(false);
  expect(isLocalDockerEndpoint("https://docker.example.com")).toBe(false);
});

test("parseProcStat extracts utime+stime and starttime even when comm contains spaces and parens", () => {
  const stat =
    "1234 (my (weird) proc) S 1 1234 1234 0 -1 4194304 10 0 0 0 15 7 0 0 20 0 1 0 987654 100 20";
  expect(parseProcStat(stat)).toEqual({
    cpuTicks: 22,
    startTicks: "987654",
  });
});

test("verifyContainerProcIdentity requires matching cgroup container ID and cmdline", () => {
  const id = "a".repeat(64);
  const cmd = ["/bin/sh", "-c", "echo ok"];
  expect(
    verifyContainerProcIdentity({
      containerId: id,
      expectedCmd: cmd,
      cgroupText: `0::/system.slice/docker-${id}.scope\n`,
      cmdlineRaw: "/bin/sh\0-c\0echo ok\0",
    })
  ).toEqual({ ok: true });

  expect(
    verifyContainerProcIdentity({
      containerId: id,
      expectedCmd: cmd,
      cgroupText: "0::/user.slice/unrelated.scope\n",
      cmdlineRaw: "/bin/sh\0-c\0echo ok\0",
    }).ok
  ).toBe(false);

  expect(
    verifyContainerProcIdentity({
      containerId: id,
      expectedCmd: cmd,
      cgroupText: `0::/docker/${id}\n`,
      cmdlineRaw: "/bin/sh\0-c\0different\0",
    }).ok
  ).toBe(false);
});

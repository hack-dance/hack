import { expect, test } from "bun:test";
import { chmod, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

async function waitForFile(path: string): Promise<void> {
  const deadline = Date.now() + 5000;
  while (!(await Bun.file(path).exists()) && Date.now() < deadline) {
    await Bun.sleep(10);
  }
  expect(await Bun.file(path).exists()).toBe(true);
}

for (const secondInterrupt of [false, true]) {
  test(`foreground Compose ${secondInterrupt ? "forwards a second interrupt" : "awaits graceful shutdown past two seconds"}`, async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-compose-signal-"));
    const docker = join(root, "docker");
    await Bun.write(
      docker,
      `#!${process.execPath}
let stopping = false;
setTimeout(() => process.exit(99), 8000);
process.on("SIGINT", () => {
  if (stopping) process.exit(42);
  stopping = true;
  void Bun.write(${JSON.stringify(join(root, "stopping"))}, "yes");
  setTimeout(async () => {
    await Bun.write(${JSON.stringify(join(root, "stopped"))}, "yes");
    process.exit(0);
  }, 2500);
});
await Bun.write(${JSON.stringify(join(root, "ready"))}, "yes");
setInterval(() => {}, 1000);
`
    );
    await chmod(docker, 0o700);
    const child = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "fixtures/compose-foreground.ts"),
        root,
      ],
      {
        detached: true,
        stdin: "ignore",
        stdout: "ignore",
        stderr: "inherit",
      }
    );
    const timeout = setTimeout(() => child.kill("SIGKILL"), 10_000);
    try {
      await waitForFile(join(root, "ready"));
      process.kill(-child.pid, "SIGINT");
      await waitForFile(join(root, "stopping"));
      if (secondInterrupt) {
        process.kill(-child.pid, "SIGINT");
      }
      expect(await child.exited).toBe(130);
      expect(await Bun.file(join(root, "stopped")).exists()).toBe(
        !secondInterrupt
      );
      const result = await Bun.file(join(root, "result.json")).json();
      expect(result).toEqual({ code: 130, before: 0, after: 0 });
    } finally {
      clearTimeout(timeout);
      if (child.exitCode === null) {
        child.kill("SIGKILL");
        await child.exited;
      }
      await rm(root, { recursive: true, force: true });
    }
  }, 15_000);
}

for (const dirBytes of [59, 60]) {
  test(`foreground Compose sends one interrupt at the ${dirBytes + 44}-byte socket boundary`, async () => {
    const root = await mkdtemp(join(tmpdir(), "hack-compose-relay-"));
    // Go cleans the path before binding. Include a multibyte character.
    const temp = `/${"a".repeat(dirBytes - 3)}é//./`;
    await Bun.write(
      join(root, "plugin"),
      `#!/bin/sh
trap 'touch direct; exit 0' INT
touch ready
i=0
while test "$i" -lt 50; do
    sleep .04 || :
    i=$((i+1))
done
`
    );
    const docker = join(root, "docker");
    await Bun.write(
      docker,
      `#!/bin/sh
test "$TMPDIR" = '${temp}' || exit 95
trap 'touch launcher' INT
/bin/sh plugin
`
    );
    await chmod(docker, 0o700);
    const child = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "fixtures/compose-foreground.ts"),
        root,
      ],
      {
        detached: true,
        stdin: "ignore",
        stdout: "ignore",
        stderr: "inherit",
        env: { ...process.env, TMPDIR: temp },
      }
    );
    try {
      await waitForFile(join(root, "ready"));
      process.kill(-child.pid, "SIGINT");
      expect(await child.exited).toBe(130);
      expect(await Bun.file(join(root, "launcher")).exists()).toBe(true);
      expect(await Bun.file(join(root, "direct")).exists()).toBe(
        process.platform === "darwin" && dirBytes === 60
      );
    } finally {
      if (child.exitCode === null) {
        child.kill("SIGKILL");
        await child.exited;
      }
      await rm(root, { recursive: true, force: true });
    }
  }, 15_000);
}

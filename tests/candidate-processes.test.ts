import { expect, test } from "bun:test";
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DAEMON_PROCESS_TITLE } from "../src/constants.ts";
import {
  candidateProcesses,
  candidateProcessSummary,
  inspectCandidateProcesses,
} from "../src/lib/candidate-processes.ts";

test("a renamed daemon is counted through its kernel executable image", async () => {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "candidate-title-")));
  const root = join(home, ".hack-next");
  const bundle = join(root, "versions/5.0.0-next.1/bundle");
  mkdirSync(bundle, { recursive: true });
  const executable = join(bundle, "hack-cli");
  copyFileSync(process.execPath, executable);
  chmodSync(executable, 0o700);
  const child = Bun.spawn(
    [
      executable,
      "--no-env-file",
      "--eval",
      `process.title = ${JSON.stringify(DAEMON_PROCESS_TITLE)}; console.log("ready"); process.stdin.resume();`,
    ],
    {
      cwd: root,
      env: { ...process.env, BUN_OPTIONS: "" },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 10_000,
    }
  );
  try {
    const reader = child.stdout.getReader();
    const ready = await reader.read();
    expect(new TextDecoder().decode(ready.value)).toContain("ready");
    reader.releaseLock();
    const report = await candidateProcesses({
      root,
      installed: ["5.0.0-next.1", "5.0.0-next.2"],
      selected: "5.0.0-next.2",
    });
    expect(report.running).toContainEqual({
      pid: child.pid,
      version: "5.0.0-next.1",
      command: "hack-cli",
    });
    expect(candidateProcessSummary(report)).toContain(
      "1 process still on 5.0.0-next.1"
    );
    writeFileSync(
      join(root, ".selection.json"),
      JSON.stringify({
        installed: { "5.0.0-next.1": "fixture", "5.0.0-next.2": "fixture" },
        selected: "5.0.0-next.2",
      })
    );
    const alias = join(home, "alias");
    symlinkSync(home, alias);
    const aliasedReport = await inspectCandidateProcesses({
      homeDir: alias,
      execPath: "/unrelated/hack",
    });
    expect(aliasedReport?.running).toContainEqual({
      pid: child.pid,
      version: "5.0.0-next.1",
      command: "hack-cli",
    });
  } finally {
    child.stdin.end();
    await child.exited;
    rmSync(home, { recursive: true, force: true });
  }
}, 15_000);

test("candidate diagnostics count executable versions without retaining command arguments", async () => {
  const root = "/private/channel with spaces";
  const a = `${root}/versions/5.0.0-next.1/bundle/hack-cli`;
  const b = `${root}/versions/5.0.0-next.2/bundle/hack-cli`;
  const report = await candidateProcesses({
    root,
    installed: ["5.0.0-next.2", "5.0.0-next.1"],
    selected: "5.0.0-next.2",
    processTable: ` 11 ${a} mcp serve --private-value do-not-retain\n 12 /bin/sh ${a} host exec\n 13 ${a} daemon run\n 14 ${b} upgrade check\n 15 echo ${a}\n 16 ${a}.foreign mcp serve\n`,
  });
  expect(report.running.map((item) => item.pid)).toEqual([11, 12, 13, 14]);
  expect(JSON.stringify(report)).not.toContain("do-not-retain");
  expect(candidateProcessSummary(report)).toContain(
    "5.0.0-next.2 installed; selected 5.0.0-next.2; 3 processes still on 5.0.0-next.1 (PIDs 11, 12, 13)"
  );
});

for (const selected of [null, "5.0.0-next.1"]) {
  test(`diagnostics expose newest processes after selecting ${selected ?? "stable"}`, async () => {
    const report = await candidateProcesses({
      root: "/channel",
      installed: ["5.0.0-next.1", "5.0.0-next.2"],
      selected,
      processTable:
        " 42 /channel/versions/5.0.0-next.2/bundle/hack-cli daemon run\n",
    });
    expect(candidateProcessSummary(report)).toContain(
      "1 process still on 5.0.0-next.2 (PIDs 42)"
    );
  });
}

test("a retained companion is visible by path and by the daemon's kernel image", async () => {
  const root = "/channel root";
  const version = "5.0.0-next.39";
  const executable = `${root}/versions/${version}/bundle/hack-cli-compat`;
  const report = await candidateProcesses({
    root,
    installed: [version, "5.0.0-next.40"],
    selected: "5.0.0-next.40",
    processTable: [
      ` 11 ${executable} daemon run`,
      ` 12 ${DAEMON_PROCESS_TITLE}`,
      ` 13 ${executable}-backup`,
      ` 14 worker ${executable}`,
    ].join("\n"),
    readImage: async (pid) => (pid === 12 ? { executable } : null),
  });
  expect(report.complete).toBe(true);
  expect(report.running).toEqual([
    { pid: 11, version, command: "hack-cli-compat" },
    { pid: 12, version, command: "hack-cli-compat" },
  ]);
});

test("a failed process observation is unknown, never zero old processes", async () => {
  const report = await candidateProcesses({
    root: "/channel",
    installed: ["5.0.0-next.2"],
    selected: "5.0.0-next.2",
    processTable: null,
  });
  expect(report.complete).toBe(false);
  expect(candidateProcessSummary(report)).toContain("unknown");
  expect(candidateProcessSummary(report)).not.toContain("no older");
});

test("an unreadable titled process preserves observed versions and reports the uncertainty", async () => {
  const root = "/private/channel";
  const report = await candidateProcesses({
    root,
    installed: ["5.0.0-next.1", "5.0.0-next.2"],
    selected: "5.0.0-next.2",
    processTable: ` 11 ${root}/versions/5.0.0-next.1/bundle/hack-cli mcp serve\n 12 ${DAEMON_PROCESS_TITLE}\n`,
    readImage: async () => null,
  });
  expect(report.complete).toBe(false);
  expect(candidateProcessSummary(report)).toContain(
    "1 process still on 5.0.0-next.1"
  );
  expect(candidateProcessSummary(report)).toContain("could not be inspected");
});

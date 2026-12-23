import { expect, spyOn, test } from "bun:test";
import { setNoInteractiveFlag } from "../src/lib/interactivity.ts";
import { display } from "../src/ui/display.ts";
import {
  captureLoggedProblems,
  logger,
  setLoggerBackendOverride,
} from "../src/ui/logger.ts";
import { choicePrompt, confirmPrompt, textPrompt } from "../src/ui/prompts.ts";
import { restoreEnv } from "./helpers/env.ts";

for (const legacy of ["gum", "clack", "console", "plain", undefined]) {
  test(`warnings and failures stay on stderr with HACK_LOGGER=${String(legacy)}`, () => {
    const saved = process.env.HACK_LOGGER;
    const stdout = spyOn(process.stdout, "write").mockReturnValue(true);
    const stderr = spyOn(process.stderr, "write").mockReturnValue(true);
    const problems = captureLoggedProblems();
    try {
      setLoggerBackendOverride({ backend: null });
      restoreEnv("HACK_LOGGER", legacy);
      logger.warn({
        message: "--quiet\r\nanother line",
        fields: { z: 2, a: "x" },
      });
      logger.error({ message: "-failed\n\nread the hint" });
      expect(stdout).not.toHaveBeenCalled();
      expect(stderr.mock.calls.map(([s]) => String(s))).toEqual([
        "WARN: --quiet\r\nanother line (a=x, z=2)\n",
        "ERROR: -failed\n\nread the hint\n",
      ]);
      expect(problems.last()).toBe("-failed\n\nread the hint");
    } finally {
      problems.stop();
      stdout.mockRestore();
      stderr.mockRestore();
      restoreEnv("HACK_LOGGER", saved);
    }
  });
}

test("display text that looks like a flag stays literal", async () => {
  const stdout = spyOn(process.stdout, "write").mockReturnValue(true);
  try {
    await display.section("--heading");
    await display.table({ columns: ["-a"], rows: [["--print"]] });
    await display.columns({ blocks: ["--help"] });
    await display.panel({ title: "--task", lines: ["--command"] });
    await display.kv({ entries: [["-x", "--file"]] });
    const text = stdout.mock.calls.map(([s]) => String(s)).join("");
    for (const value of [
      "--heading",
      "-a",
      "--print",
      "--help",
      "--task",
      "--command",
      "-x",
      "--file",
    ]) {
      expect(text).toContain(value);
    }
  } finally {
    stdout.mockRestore();
  }
});

test("non-interactive prompts cannot accept suggested answers", async () => {
  setNoInteractiveFlag({ enabled: true });
  try {
    expect(await confirmPrompt({ prompt: "--yes", default: true })).toEqual({
      ok: false,
    });
    expect(
      await choicePrompt({ header: "--select", options: ["--one"] })
    ).toEqual({ ok: false });
    expect(await textPrompt({ prompt: "--input", value: "-v" })).toEqual({
      ok: false,
    });
  } finally {
    setNoInteractiveFlag({ enabled: false });
  }
});

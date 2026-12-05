import { afterEach, expect, test } from "bun:test";
import { logger, setLoggerBackendOverride } from "../src/ui/logger.ts";
import { restoreEnv } from "./helpers/env.ts";

/**
 * HACK-2938: `logger.debug` printed `DEBUG: ...` into ordinary output under the
 * console backend (for example `Skipped git info/exclude update (ENOENT)`).
 * Debug lines now print only with HACK_DEBUG=1.
 */
const saved = process.env.HACK_DEBUG;

afterEach(() => {
  restoreEnv("HACK_DEBUG", saved);
  setLoggerBackendOverride({ backend: null });
});

function captured(run: () => void): string {
  const chunks: string[] = [];
  const write = (chunk: string | Uint8Array): boolean => {
    chunks.push(
      typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)
    );
    return true;
  };
  const out = process.stdout.write;
  const err = process.stderr.write;
  process.stdout.write = write as typeof process.stdout.write;
  process.stderr.write = write as typeof process.stderr.write;
  const log = console.log;
  const error = console.error;
  console.log = (...args: unknown[]) => void chunks.push(`${args.join(" ")}\n`);
  console.error = (...args: unknown[]) =>
    void chunks.push(`${args.join(" ")}\n`);
  try {
    run();
  } finally {
    process.stdout.write = out;
    process.stderr.write = err;
    console.log = log;
    console.error = error;
  }
  return chunks.join("");
}

test("debug lines stay hidden without HACK_DEBUG and show with it", () => {
  setLoggerBackendOverride({ backend: "console" });
  restoreEnv("HACK_DEBUG", undefined);
  expect(
    captured(() => logger.debug({ message: "synthetic debug line" }))
  ).toBe("");
  process.env.HACK_DEBUG = "1";
  expect(
    captured(() => logger.debug({ message: "synthetic debug line" }))
  ).toContain("synthetic debug line");
});

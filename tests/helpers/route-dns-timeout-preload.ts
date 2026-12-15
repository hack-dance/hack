import { mock } from "bun:test";
import * as shell from "../../src/lib/shell.ts";

// Child processes only. Exercise the real route classifier with an unavailable
// resolver, including macOS's absolute command that a PATH stub cannot catch.
const execute = shell.exec;
const exec: typeof execute = (command, options) => {
  if (command[0] === "/usr/bin/dscacheutil" || command[0] === "getent") {
    return Promise.resolve({ exitCode: 124, stdout: "", stderr: "" });
  }
  return execute(command, options);
};
mock.module("../../src/lib/shell.ts", () => ({ ...shell, exec }));

import { expect, test } from "bun:test";
import {
  dockerStepsSkippedMessage,
  globalInstallNextSteps,
} from "../src/commands/global.ts";
import { resolveCandidateLauncher } from "../src/lib/candidate-launcher.ts";

test("global install next steps use plain hack for the stable CLI", () => {
  const stable = resolveCandidateLauncher({ env: {} });
  expect(stable.command).toBe("hack");
  expect(
    globalInstallNextSteps({
      loggingEnabled: false,
      command: (args) => [stable.command, ...args].join(" "),
    })
  ).toBe(
    [
      "Next:",
      "- Logs: hack logs (for Loki and Grafana: hack global up --logging)",
      "- Start a repo with: hack init && hack up",
    ].join("\n")
  );
});

test("global install next steps name the candidate launcher", () => {
  const text = globalInstallNextSteps({
    loggingEnabled: false,
    command: (args) => ["~/.hack-next/bin/hack-next", ...args].join(" "),
  });
  expect(text).toContain(
    "- Start a repo with: ~/.hack-next/bin/hack-next init && ~/.hack-next/bin/hack-next up"
  );
  expect(text).toContain("~/.hack-next/bin/hack-next global up --logging");
  expect(text).not.toMatch(/(^|[\s:(])hack (init|up|logs|global)/);
});

test("the no-Docker global install line names the launcher in its rerun hint", () => {
  expect(
    dockerStepsSkippedMessage((args) => ["hack", ...args].join(" "))
  ).toEndWith("install Docker and rerun hack global install.");
  expect(
    dockerStepsSkippedMessage((args) =>
      ["~/.hack-next/bin/hack-next", ...args].join(" ")
    )
  ).toEndWith(
    "install Docker and rerun ~/.hack-next/bin/hack-next global install."
  );
});

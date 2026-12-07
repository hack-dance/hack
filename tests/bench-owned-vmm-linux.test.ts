import { expect, test } from "bun:test";
import { escapeComposeCommand } from "../scripts/bench-owned-vmm-linux.ts";

test("benchmark Compose commands preserve shell variables without interpolation", () => {
  expect(escapeComposeCommand("wait $PID; echo ${CR}; wait $!; echo $$")).toBe(
    "wait $$PID; echo $${CR}; wait $$!; echo $$$$"
  );
});

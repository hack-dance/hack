import { describe, expect, test } from "bun:test";
import {
  DIRECT_BALLOON_RECLAIM_SETTING,
  nativeVmmBackendEnvironment,
} from "../src/backends/native-vmm-backend.ts";

describe("Direct VM memory release setting", () => {
  test("keeps the caller's value on Direct requests", () => {
    for (const value of ["0", "false", "off", "1"]) {
      const env = { [DIRECT_BALLOON_RECLAIM_SETTING]: value };
      expect(
        nativeVmmBackendEnvironment(["direct-vmm", "project", "up"], env)
      ).toEqual(env);
    }
  });

  test("adds nothing when unset and never reaches the shared pool", () => {
    expect(
      nativeVmmBackendEnvironment(["direct-vmm", "project", "up"], {})
    ).toEqual({});
    for (const family of ["runtime", "graph"]) {
      expect(
        nativeVmmBackendEnvironment([family, "up"], {
          [DIRECT_BALLOON_RECLAIM_SETTING]: "0",
        })
      ).toEqual({});
    }
  });
});

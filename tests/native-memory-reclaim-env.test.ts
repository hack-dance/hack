import { describe, expect, test } from "bun:test";
import {
  NATIVE_POST_START_RECLAIM_SETTING,
  nativePostStartReclaimEnvironment,
} from "../src/backends/native-memory-reclaim.ts";

describe("nativePostStartReclaimEnvironment", () => {
  test("returns empty object when unset or empty", () => {
    expect(nativePostStartReclaimEnvironment(["graph", "serve"], {})).toEqual(
      {}
    );
    expect(
      nativePostStartReclaimEnvironment(["runtime", "up"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "",
      })
    ).toEqual({});
  });

  test("forwards HACK_NATIVE_POST_START_RECLAIM=1 for runtime and graph commands", () => {
    expect(
      nativePostStartReclaimEnvironment(["graph", "serve"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "1",
      })
    ).toEqual({ [NATIVE_POST_START_RECLAIM_SETTING]: "1" });
    expect(
      nativePostStartReclaimEnvironment(["runtime", "up"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "1",
      })
    ).toEqual({ [NATIVE_POST_START_RECLAIM_SETTING]: "1" });
  });

  test("ignores unrelated commands", () => {
    expect(
      nativePostStartReclaimEnvironment(["project", "plan"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "invalid",
      })
    ).toEqual({});
  });

  test("refuses invalid non-empty values for runtime and graph commands", () => {
    expect(() =>
      nativePostStartReclaimEnvironment(["graph", "serve"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "true",
      })
    ).toThrow(/HACK_NATIVE_POST_START_RECLAIM/);
    expect(() =>
      nativePostStartReclaimEnvironment(["runtime", "up"], {
        [NATIVE_POST_START_RECLAIM_SETTING]: "0",
      })
    ).toThrow(/HACK_NATIVE_POST_START_RECLAIM/);
  });
});

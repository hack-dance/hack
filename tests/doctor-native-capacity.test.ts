import { expect, test } from "bun:test";
import { buildDoctorJsonData } from "../src/commands/doctor.ts";
import {
  NATIVE_START_CAPACITY_CHECK,
  nativeStartCapacityCheck,
  readNativeStartCapacity,
} from "../src/lib/doctor-native-capacity.ts";

/**
 * HACK-3001: doctor's `native start capacity` check reads the runtime's host
 * probe and says what a start would, with the numbers a refused `hack up`
 * prints. It reports numbers and closed reasons only, never runtime text.
 */

const GIB = 1024 ** 3;
const FIRST_START = "new-pool-storage-overlay-host-reserve";

/** A `runtime probe --profile development --json` reply. */
function probe(overrides: Record<string, unknown> = {}) {
  return {
    profile: "development",
    host_supported: true,
    free_memory_bytes: 1 * GIB,
    minimum_free_memory_bytes: 10 * GIB,
    free_plus_file_cache_estimate_bytes: 24 * GIB,
    memory_budget_basis: "free-plus-file-cache-estimate",
    memory_pressure: "normal",
    disk_free_bytes: 200 * GIB,
    minimum_disk_free_bytes: 58 * GIB,
    disk_budget_basis: FIRST_START,
    thermal_normal: true,
    admitted: true,
    reasons: [],
    ...overrides,
  };
}

const DISK = {
  kind: "disk",
  free_bytes: 55.5 * GIB,
  required_bytes: 58 * GIB,
  basis: FIRST_START,
  existing_pool_required_bytes: 16 * GIB,
};
const MEMORY = {
  kind: "memory",
  available_bytes: 6.25 * GIB,
  required_bytes: 10 * GIB,
  basis: "free-plus-file-cache-estimate",
};

test("a running shared pool skips its probe without promising capacity for another VM", () => {
  const check = nativeStartCapacityCheck({
    running: true,
    probe: probe({ admitted: false, refusal: { version: 1, reasons: [DISK] } }),
  });
  expect(check).toEqual({
    name: NATIVE_START_CAPACITY_CHECK,
    status: "ok",
    message:
      "The shared pool is running. Projects that join it skip the pool startup check.",
    nativeStartCapacity: {
      state: "running",
      diskFreeBytes: null,
      diskRequiredBytes: null,
      firstStart: null,
      memoryAvailableBytes: null,
      memoryRequiredBytes: null,
      reasons: [],
    },
  });
});

test("an admitted probe reports the room there is and what this start needs", () => {
  expect(nativeStartCapacityCheck({ running: false, probe: probe() })).toEqual({
    name: NATIVE_START_CAPACITY_CHECK,
    status: "ok",
    message:
      "This Mac has room to start the shared pool. Free disk is 200 GiB (a first start needs 58 GiB). Available memory is 24 GiB (a start needs 10 GiB).",
    nativeStartCapacity: {
      state: "admitted",
      diskFreeBytes: 200 * GIB,
      diskRequiredBytes: 58 * GIB,
      firstStart: true,
      memoryAvailableBytes: 24 * GIB,
      memoryRequiredBytes: 10 * GIB,
      reasons: [],
    },
  });
  // With the VM's disks in place the start needs the reserve alone.
  for (const basis of [
    "verified-stopped-owned-pool-host-reserve",
    "verified-live-owned-pool-host-reserve",
  ]) {
    const later = nativeStartCapacityCheck({
      running: false,
      probe: probe({
        disk_free_bytes: 30.75 * GIB,
        minimum_disk_free_bytes: 16 * GIB,
        disk_budget_basis: basis,
      }),
    });
    expect(later.message).toBe(
      "This Mac has room to start the shared pool. Free disk is 30.7 GiB (a start with the VM in place needs 16 GiB). Available memory is 24 GiB (a start needs 10 GiB)."
    );
    expect(later.nativeStartCapacity.firstStart).toBe(false);
  }
  // A number the runtime could not read is left out, not guessed.
  const partial = nativeStartCapacityCheck({
    running: false,
    probe: probe({
      disk_free_bytes: null,
      disk_budget_basis: "synthetic-basis",
    }),
  });
  expect(partial.message).toBe(
    "This Mac has room to start the shared pool. Available memory is 24 GiB (a start needs 10 GiB)."
  );
  expect(partial.nativeStartCapacity).toMatchObject({
    state: "admitted",
    diskFreeBytes: null,
    firstStart: null,
  });
});

test("a pool refusal keeps the numbers without predicting a Direct VM refusal", () => {
  const check = nativeStartCapacityCheck({
    running: false,
    probe: probe({
      disk_free_bytes: 55.5 * GIB,
      free_plus_file_cache_estimate_bytes: 6.25 * GIB,
      admitted: false,
      reasons: ["synthetic-secret-diagnostic"],
      refusal: { version: 1, reasons: [MEMORY, DISK] },
    }),
  });
  expect(check.status).toBe("warn");
  // Printed whole in the human summary, not folded into a group count.
  expect(check.standaloneSummary).toBe(true);
  expect(check.message).toBe(
    "The shared pool cannot start now. This check does not cover Direct VMs. Available memory is 6.2 GiB (free plus file cache). The pool needs 10 GiB. Free disk is 55.5 GiB. The first pool start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space and close applications to free memory, then run hack up."
  );
  expect(check.nativeStartCapacity).toEqual({
    state: "refused",
    diskFreeBytes: 55.5 * GIB,
    diskRequiredBytes: 58 * GIB,
    firstStart: true,
    memoryAvailableBytes: 6.25 * GIB,
    memoryRequiredBytes: 10 * GIB,
    reasons: [
      {
        kind: "memory",
        availableBytes: 6.25 * GIB,
        requiredBytes: 10 * GIB,
        basis: "free-plus-file-cache-estimate",
      },
      {
        kind: "disk",
        freeBytes: 55.5 * GIB,
        requiredBytes: 58 * GIB,
        basis: FIRST_START,
        existingPoolRequiredBytes: 16 * GIB,
      },
    ],
  });
  expect(JSON.stringify(check)).not.toContain("synthetic-secret-diagnostic");
});

test("a refusal with no readable reasons, and no answer at all, warn without guessing", () => {
  for (const refusal of [
    undefined,
    { version: 2, reasons: [DISK] },
    { version: 1, reasons: [{ kind: "synthetic" }] },
  ]) {
    const check = nativeStartCapacityCheck({
      running: false,
      probe: probe({
        admitted: false,
        reasons: ["synthetic-secret-diagnostic"],
        ...(refusal ? { refusal } : {}),
      }),
    });
    expect(check).toMatchObject({
      status: "warn",
      message:
        "The shared pool cannot start now. The runtime gave no reason this version can read.",
      nativeStartCapacity: { state: "refused", reasons: [] },
    });
  }
  for (const reply of [null, undefined, "admitted", [], {}, { admitted: 1 }]) {
    expect(readNativeStartCapacity(reply).state).toBe("unknown");
    expect(
      nativeStartCapacityCheck({ running: false, probe: reply })
    ).toMatchObject({
      status: "warn",
      message:
        "Hack could not check shared pool capacity. The runtime probe gave no answer.",
      nativeStartCapacity: { state: "unknown", reasons: [] },
    });
  }
});

test("doctor JSON reports it as a native machine check with the nativeStartCapacity field", () => {
  const check = nativeStartCapacityCheck({
    running: false,
    probe: probe({
      disk_free_bytes: 55.5 * GIB,
      admitted: false,
      refusal: { version: 1, reasons: [DISK] },
    }),
  });
  const data = buildDoctorJsonData({
    results: [{ ...check, scope: "machine", durationMs: 1 }],
  });
  expect(data.checks[0]).toMatchObject({
    id: NATIVE_START_CAPACITY_CHECK,
    status: "warn",
    area: "native",
    scope: "machine",
    nativeStartCapacity: {
      state: "refused",
      diskFreeBytes: 55.5 * GIB,
      diskRequiredBytes: 58 * GIB,
    },
  });
  // No path in the structured report.
  expect(JSON.stringify(data.checks[0]?.nativeStartCapacity)).not.toContain(
    "/"
  );
});

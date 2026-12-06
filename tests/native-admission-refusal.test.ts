import { expect, test } from "bun:test";
import {
  isNativeAdmissionRefusal,
  nativeAdmissionObserved,
  nativeAdmissionReasonSentence,
  nativeAdmissionRefusalMessage,
  nativeAdmissionRefusalText,
  nativeAdmissionRemedy,
  nativeAdmissionRequired,
  readNativeAdmissionRefusal,
} from "../src/backends/native-admission-refusal.ts";

/**
 * HACK-3001: the closed reasons of a refused native start, and the sentences
 * the CLI writes from them. The runtime sends kinds and numbers only; nothing
 * the runtime wrote as text is ever printed.
 */

const GIB = 1024 ** 3;
const FIRST_START = "new-pool-storage-overlay-host-reserve";

/** Every reason the runtime can send, in the order it checks them. */
const RUNTIME_REASONS = [
  { kind: "host" },
  {
    kind: "memory",
    available_bytes: 6.25 * GIB,
    required_bytes: 10 * GIB,
    basis: "free-plus-file-cache-estimate",
  },
  { kind: "memory_pressure", state: "critical" },
  { kind: "load" },
  {
    kind: "disk",
    free_bytes: 55.5 * GIB,
    required_bytes: 58 * GIB,
    basis: FIRST_START,
    existing_pool_required_bytes: 16 * GIB,
  },
  { kind: "thermal" },
  { kind: "swap" },
] as const;

const SENTENCES = [
  "The native engine needs an Apple Silicon Mac.",
  "Available memory is 6.2 GiB (free plus file cache); a native start needs 10 GiB.",
  "macOS reports critical memory pressure; a native start needs it to ease first.",
  "The one-minute load is at or above this profile's ceiling.",
  "Free disk is 55.5 GiB; the first native start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB.",
  "macOS reports a thermal or performance warning; a native start needs none.",
  "macOS swapped memory out while the start was being checked; a native start needs a host that is not swapping.",
];

function read(reasons: readonly unknown[], version: unknown = 1) {
  return readNativeAdmissionRefusal({ version, reasons });
}

test("each reason the runtime can send reads into one sentence with its numbers", () => {
  const refusal = read(RUNTIME_REASONS);
  expect(refusal?.reasons.map((reason) => reason.kind)).toEqual(
    RUNTIME_REASONS.map((reason) => reason.kind)
  );
  expect(refusal?.reasons.map(nativeAdmissionReasonSentence)).toEqual(
    SENTENCES
  );
  // Read alone, each one gives the same sentence.
  for (const [index, reason] of RUNTIME_REASONS.entries()) {
    const single = read([reason]);
    expect(single?.reasons).toHaveLength(1);
    expect(single && nativeAdmissionRefusalText(single)).toBe(
      SENTENCES[index] ?? ""
    );
  }
});

test("the read refusal carries the runtime's numbers under the CLI's field names", () => {
  expect(read([RUNTIME_REASONS[4], RUNTIME_REASONS[1]])).toEqual({
    reasons: [
      {
        kind: "disk",
        freeBytes: 55.5 * GIB,
        requiredBytes: 58 * GIB,
        basis: FIRST_START,
        existingPoolRequiredBytes: 16 * GIB,
      },
      {
        kind: "memory",
        availableBytes: 6.25 * GIB,
        requiredBytes: 10 * GIB,
        basis: "free-plus-file-cache-estimate",
      },
    ],
  });
});

test("the other budgets and pressure levels have their own sentences", () => {
  const sentence = (reason: unknown) => {
    const refusal = read([reason]);
    return refusal ? nativeAdmissionRefusalText(refusal) : undefined;
  };
  expect(
    sentence({
      kind: "disk",
      free_bytes: 12 * GIB,
      required_bytes: 16 * GIB,
      basis: "verified-stopped-owned-pool-host-reserve",
    })
  ).toBe(
    "Free disk is 12 GiB; a native start with the VM in place needs 16 GiB free."
  );
  expect(
    sentence({
      kind: "disk",
      free_bytes: 12 * GIB,
      required_bytes: 16 * GIB,
      basis: "verified-live-owned-pool-host-reserve",
    })
  ).toBe(
    "Free disk is 12 GiB; a native start with the VM in place needs 16 GiB free."
  );
  expect(
    sentence({
      kind: "disk",
      free_bytes: 30 * GIB,
      required_bytes: 58 * GIB,
      basis: FIRST_START,
    })
  ).toBe("Free disk is 30 GiB; the first native start needs 58 GiB free.");
  expect(
    sentence({
      kind: "disk",
      free_bytes: 1 * GIB,
      required_bytes: 4 * GIB,
      basis: "research-floor",
    })
  ).toBe("Free disk is 1 GiB; the research profile needs 4 GiB free.");
  expect(
    sentence({
      kind: "memory",
      available_bytes: 1 * GIB,
      required_bytes: 2 * GIB,
      basis: "raw-free-pages",
    })
  ).toBe("Free memory is 1 GiB; the research profile needs 2 GiB.");
  expect(sentence({ kind: "memory_pressure", state: "warning" })).toBe(
    "macOS reports memory pressure at the warning level; this profile needs normal pressure."
  );
  expect(sentence({ kind: "memory_pressure", state: "unknown" })).toBe(
    "macOS memory pressure could not be read; a native start needs a known level."
  );
});

test("an amount just under a requirement never prints as the requirement", () => {
  expect(nativeAdmissionObserved(58 * GIB - 1)).toBe("57.9 GiB");
  expect(nativeAdmissionObserved(58 * GIB)).toBe("58 GiB");
  expect(nativeAdmissionObserved(0)).toBe("0 GiB");
  expect(nativeAdmissionRequired(58 * GIB)).toBe("58 GiB");
  expect(nativeAdmissionRequired(58 * GIB + 1)).toBe("58.1 GiB");
  const refusal = read([
    {
      kind: "disk",
      free_bytes: 58 * GIB - 1,
      required_bytes: 58 * GIB,
      basis: FIRST_START,
      existing_pool_required_bytes: 16 * GIB,
    },
  ]);
  expect(refusal && nativeAdmissionRefusalText(refusal)).toStartWith(
    "Free disk is 57.9 GiB; the first native start needs 58 GiB free"
  );
});

test("anything but the exact versioned diagnostic is dropped whole", () => {
  const disk = RUNTIME_REASONS[4];
  const memory = RUNTIME_REASONS[1];
  const refused: readonly unknown[] = [
    undefined,
    null,
    "admission_rejected",
    [],
    {},
    { version: 1 },
    { version: 1, reasons: [] },
    { version: 1, reasons: "disk" },
    { version: 2, reasons: [disk] },
    { version: "1", reasons: [disk] },
    { version: 1, reasons: [disk], message: "synthetic-secret-diagnostic" },
    // One unreadable reason drops the readable ones with it.
    { version: 1, reasons: [disk, { kind: "synthetic" }] },
    { version: 1, reasons: [disk, "disk"] },
    { version: 1, reasons: [disk, disk] },
    { version: 1, reasons: [{ kind: "host", note: "synthetic" }] },
    { version: 1, reasons: [{ ...disk, message: "synthetic" }] },
    { version: 1, reasons: [{ ...disk, basis: "synthetic-basis" }] },
    { version: 1, reasons: [{ ...disk, free_bytes: -1 }] },
    { version: 1, reasons: [{ ...disk, free_bytes: 1.5 }] },
    { version: 1, reasons: [{ ...disk, free_bytes: "55" }] },
    { version: 1, reasons: [{ ...disk, free_bytes: 2 ** 60 }] },
    // A reason that is not a shortfall is not a reason.
    { version: 1, reasons: [{ ...disk, free_bytes: 58 * GIB }] },
    { version: 1, reasons: [{ ...memory, available_bytes: 10 * GIB }] },
    // Only a first start has a smaller later requirement.
    {
      version: 1,
      reasons: [{ ...disk, basis: "verified-stopped-owned-pool-host-reserve" }],
    },
    { version: 1, reasons: [{ ...disk, existing_pool_required_bytes: 0 }] },
    {
      version: 1,
      reasons: [{ ...disk, existing_pool_required_bytes: 58 * GIB }],
    },
    { version: 1, reasons: [{ ...memory, basis: "synthetic-basis" }] },
    { version: 1, reasons: [{ kind: "memory_pressure", state: "normal" }] },
    { version: 1, reasons: [{ kind: "memory_pressure" }] },
    {
      version: 1,
      reasons: Array.from({ length: 8 }, () => ({ kind: "host" })),
    },
  ];
  for (const value of refused) {
    expect(readNativeAdmissionRefusal(value)).toBeUndefined();
  }
});

test("the message names no hack ps, retained state or pool to stop", () => {
  const refusal = read([RUNTIME_REASONS[4], RUNTIME_REASONS[1]]);
  if (!refusal) {
    throw new Error("the fixture refusal must read");
  }
  const message = nativeAdmissionRefusalMessage(refusal);
  expect(message).toBe(
    `Native start refused (admission_rejected): the native VM was not started. ${SENTENCES[4]} ${SENTENCES[1]} Free disk space and close applications to free memory, then run the command again.`
  );
  for (const text of [
    "hack ps",
    "retained",
    "recovery evidence",
    "may still be running",
    "inspect owned state",
    "doctor",
  ]) {
    expect(message).not.toContain(text);
  }
  expect(message).not.toContain("\n");
});

test("the next step follows the reasons", () => {
  const remedy = (...kinds: readonly number[]) => {
    const refusal = read(kinds.map((index) => RUNTIME_REASONS[index]));
    return refusal ? nativeAdmissionRemedy(refusal) : undefined;
  };
  expect(remedy(4)).toBe("Free disk space");
  expect(remedy(1)).toBe("Close applications to free memory");
  expect(remedy(2)).toBe("Close applications to free memory");
  expect(remedy(6)).toBe("Close applications to free memory");
  expect(remedy(5)).toBe("Let the machine settle");
  expect(remedy(3)).toBe("Let the machine settle");
  expect(remedy(1, 2, 6)).toBe("Close applications to free memory");
  expect(remedy(4, 5)).toBe("Free disk space and let the machine settle");
  expect(remedy(1, 4, 5)).toBe(
    "Free disk space, close applications to free memory and let the machine settle"
  );
  // No amount of freed disk makes an unsupported host start the VM.
  expect(remedy(0, 4)).toBe("Switch this project to the Compose engine");
});

test("a refusal crosses a process boundary only in the exact shape it was read", () => {
  const refusal = read(RUNTIME_REASONS);
  expect(isNativeAdmissionRefusal(refusal)).toBe(true);
  expect(isNativeAdmissionRefusal(JSON.parse(JSON.stringify(refusal)))).toBe(
    true
  );
  const disk = {
    kind: "disk",
    freeBytes: 55.5 * GIB,
    requiredBytes: 58 * GIB,
    basis: FIRST_START,
    existingPoolRequiredBytes: 16 * GIB,
  };
  expect(isNativeAdmissionRefusal({ reasons: [disk] })).toBe(true);
  const refused: readonly unknown[] = [
    undefined,
    null,
    {},
    { reasons: [] },
    { reasons: "disk" },
    { reasons: [disk], version: 1 },
    { reasons: [disk], message: "synthetic-secret-diagnostic" },
    { reasons: [{ ...disk, message: "synthetic-secret-diagnostic" }] },
    { reasons: [{ ...disk, freeBytes: 58 * GIB }] },
    { reasons: [{ ...disk, basis: "synthetic-basis" }] },
    // The runtime's own field names are not this frontend's shape.
    { reasons: [RUNTIME_REASONS[4]] },
    { reasons: [disk, disk] },
    { reasons: ["disk"] },
  ];
  for (const value of refused) {
    expect(isNativeAdmissionRefusal(value)).toBe(false);
  }
});

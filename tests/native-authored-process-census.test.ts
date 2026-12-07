import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { lstat, realpath } from "node:fs/promises";
import {
  assertNativeAuthoredOriginalGroupAbsent,
  assertNativeAuthoredProcessQuiescent,
  captureNativeAuthoredProcessIncarnation,
  NATIVE_PROCESS_CENSUS_MAX_MS,
  parseNativeAuthoredProcessIncarnation,
  readNativeAuthoredProcessCensus,
  requireNativeAuthoredProcessQuiescent,
} from "../src/backends/native-authored-process-incarnation.ts";
import { createNativeProcessCensusDiagnostics } from "../src/backends/native-process-census-diagnostics.ts";
import { readNativeComposeHostBootId } from "../src/lib/native-compose-private-state.ts";
import * as sessions from "../src/lib/tty-process-group.ts";

let active = 0;
let unknown = false;
beforeEach(() => {
  if (unknown) {
    throw new Error("Census control lifetime unknown; mocks retained.");
  }
});
afterEach(() => {
  if (active !== 0) {
    unknown = true;
  }
});
const raw = (pid: number, group = pid, birth = "Fri Oct 9 12:00:00 2026") =>
  ` ${pid} 45 ${group} 0 501 S ${birth} /bin/sleep\n`;
const original = {
  pid: 123,
  parent: 45,
  group: 123,
  session: "123",
  state: "live" as const,
  uid: 501,
  birth: "Fri Oct 9 12:00:00 2026",
  executable: "/bin/sleep",
  platform: "darwin" as const,
  boot: "12345678-abcd-abcd-abcd-123456789abc",
  image: { path: "/bin/sleep", dev: "1", ino: "2" },
  selected: { path: "/bin/sleep", dev: "1", ino: "2" },
};

/** Real finite printf children supply synthetic census bytes. The shipping
 * reader owns exit/EOF settlement; this control observes original exits without
 * waiting afterward to supply missing settlement. No process membership is real. */
async function standin(
  options: {
    readonly frames: readonly string[];
    readonly expiry?:
      | "before-first-child"
      | "after-disappearance"
      | "after-final-pair"
      | "churn";
    readonly foreignSession?: boolean;
    /**
     * Clock time each session inspector use takes (two per `ps` observation),
     * as on a loaded host; advanced after the observation's child completed.
     */
    readonly slowMs?: number;
    /** Successive SID lookup results for a PID; the last one repeats. */
    readonly lookups?: {
      readonly [pid: number]: readonly (number | null)[] | undefined;
    };
  },
  body: (calls: () => number) => Promise<void>
) {
  const frames = [...options.frames];
  const expiry = options.expiry;
  const foreignSession = options.foreignSession === true;
  const lookups = options.lookups ?? {};
  const looked = new Map<number, number>();
  let calls = 0;
  let inspectors = 0;
  let offset = 0;
  const exits: Array<{ phase: "pending" | "settled" | "rejected" }> = [];
  const spawn = Bun.spawn;
  const now = performance.now.bind(performance);
  const clock = spyOn(performance, "now").mockImplementation(
    () => now() + offset
  );
  const session = spyOn(
    sessions,
    "openProcessSessionInspector"
  ).mockImplementation(() => {
    const selected = ++inspectors;
    let failed = false;
    return {
      session: (pid: number) => {
        const script = lookups[pid];
        if (script !== undefined) {
          const index = looked.get(pid) ?? 0;
          looked.set(pid, index + 1);
          const sid = script[Math.min(index, script.length - 1)] ?? null;
          failed ||= sid === null;
          return sid;
        }
        if (pid !== process.pid && [88, 89, 90].includes(pid)) {
          failed = true;
          return null;
        }
        return foreignSession && pid === 77 ? 123 : pid;
      },
      close: () => {
        if (
          (expiry === "before-first-child" && selected === 1) ||
          (expiry === "after-disappearance" && failed) ||
          (expiry === "after-final-pair" && selected === 4)
        ) {
          offset = 4000;
        } else if (expiry === "churn" && failed) {
          offset += 1000;
        }
        offset += options.slowMs ?? 0;
      },
    };
  });
  const child = spyOn(Bun, "spawn").mockImplementation(() => {
    const text = frames[calls++];
    if (text === undefined) {
      throw new Error("Unexpected census child admission; values omitted.");
    }
    const captured = spawn(["/usr/bin/printf", "%s", text], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    });
    const observed: (typeof exits)[number] = { phase: "pending" };
    exits.push(observed);
    void captured.exited.then(
      (code) => {
        observed.phase = code === 0 ? "settled" : "rejected";
      },
      () => {
        observed.phase = "rejected";
      }
    );
    return captured;
  });
  active++;
  try {
    await body(() => calls);
  } finally {
    active--;
    if (exits.some((exit) => exit.phase !== "settled")) {
      unknown = true;
    }
    if (!unknown) {
      child.mockRestore();
      session.mockRestore();
      clock.mockRestore();
    }
  }
}

test("HACK-2908: a route publisher that stayed in the dead owner's session vetoes recovery; one in its own session does not", () => {
  // Seen on a real VM: the owner of a routed native-format run was killed and
  // its publisher, alive until the cleanup stops it, had only its own group.
  // The runtime now starts that publisher in a session of its own
  // (`session_publisher_command`), which this rule then leaves alone.
  const publisher = {
    pid: 456,
    parent: 1,
    group: 456,
    state: "live" as const,
    uid: 501,
    birth: "Fri Oct 9 12:00:01 2026",
    executable: "/bin/sleep",
  };
  expect(() =>
    requireNativeAuthoredProcessQuiescent(original, [
      { ...publisher, session: original.session },
    ])
  ).toThrow();
  expect(() =>
    requireNativeAuthoredProcessQuiescent(original, [
      { ...publisher, session: "456" },
    ])
  ).not.toThrow();
});

const censusTest = test.skipIf(process.platform !== "darwin");
censusTest(
  "proven disappearance discards the entire attempt and requires two fresh complete censuses",
  async () => {
    await standin(
      { frames: [raw(88), raw(77), raw(77), raw(77)] },
      async (calls) => {
        const result = await readNativeAuthoredProcessCensus(3000);
        expect(result.map((row) => row.pid)).toEqual([77]);
        expect(calls()).toBe(4);
        expect(() =>
          requireNativeAuthoredProcessQuiescent(original, result)
        ).not.toThrow();
      }
    );
  }
);
censusTest(
  "two positively disappeared rows require a wholly fresh stable successor pair",
  async () => {
    await standin(
      { frames: [raw(88), raw(77), raw(89), raw(77), raw(77), raw(77)] },
      async (calls) => {
        const result = await readNativeAuthoredProcessCensus(3000);
        expect(result.map((row) => row.pid)).toEqual([77]);
        expect(calls()).toBe(6);
        expect(() =>
          requireNativeAuthoredProcessQuiescent(original, result)
        ).not.toThrow();
      }
    );
  }
);
censusTest(
  "fresh successor foreign group, session and original PID still veto recovery",
  async () => {
    for (const [current, foreignSession] of [
      [raw(77, 123), false],
      [raw(77), true],
      [raw(123), false],
    ] as const) {
      await standin(
        { frames: [raw(88), raw(77), current, current], foreignSession },
        async (calls) => {
          const result = await readNativeAuthoredProcessCensus(3000);
          expect(calls()).toBe(4);
          expect(() =>
            requireNativeAuthoredProcessQuiescent(original, result)
          ).toThrow();
        }
      );
    }
  }
);
censusTest.each([
  {
    name: "reappeared PID",
    frames: [raw(88), raw(77), raw(88)],
    reason: "PID reappeared",
  },
  {
    name: "same live unavailable",
    frames: [raw(88), raw(88)],
    reason: "same-live-SID-unavailable",
  },
  {
    name: "reused identity",
    frames: [raw(88), raw(88, 88, "Thu Oct 8 12:00:00 2026")],
    reason: "changed",
  },
  {
    name: "live to zombie",
    frames: [raw(88), raw(88).replace(" S ", " Z ")],
    reason: "changed",
  },
  {
    name: "malformed diagnostic",
    frames: [raw(88), "garbage\n"],
    reason: "unknown",
  },
  {
    name: "unknown after disappearance",
    frames: [raw(88), raw(77), raw(89), raw(89)],
    reason: "same-live-SID-unavailable",
  },
  {
    name: "changed after disappearance",
    frames: [raw(88), raw(77), raw(89), raw(89).replace(" S ", " Z ")],
    reason: "changed",
  },
  {
    name: "reappeared PID in diagnostic",
    frames: [raw(88), raw(77), raw(89), raw(88)],
    reason: "unknown",
  },
])(
  "$name cannot restart or discard unknown membership",
  async ({ frames, reason }) => {
    await standin({ frames }, async (calls) => {
      await expect(readNativeAuthoredProcessCensus(3000)).rejects.toThrow(
        reason
      );
      expect(calls()).toBe(frames.length);
    });
  }
);
censusTest(
  "expiry after proven disappearance admits no successor child",
  async () => {
    await standin(
      { frames: [raw(88), raw(77)], expiry: "after-disappearance" },
      async (calls) => {
        await expect(readNativeAuthoredProcessCensus(3000)).rejects.toThrow(
          "(disappeared)"
        );
        expect(calls()).toBe(2);
      }
    );
  }
);
censusTest(
  "expired admission and late complete pair cannot confer successful census",
  async () => {
    for (const [expiry, frames] of [
      ["before-first-child", []],
      ["after-final-pair", [raw(77), raw(77)]],
      ["churn", [raw(88), raw(77), raw(89), raw(77), raw(90), raw(77)]],
    ] as const) {
      await standin({ frames, expiry }, async (calls) => {
        await expect(readNativeAuthoredProcessCensus(3000)).rejects.toThrow();
        expect(calls()).toBe(frames.length);
      });
    }
  }
);

censusTest(
  "opt-in phase diagnostics retain only bounded value-free counts and timings",
  async () => {
    const diagnostics = createNativeProcessCensusDiagnostics();
    await standin({ frames: [raw(77), raw(77)] }, async () => {
      const rows = await readNativeAuthoredProcessCensus(3000, { diagnostics });
      expect(rows.map((row) => row.pid)).toEqual([77]);
    });
    const report = diagnostics.snapshot();
    expect(report.samples.map((sample) => sample.phase)).toEqual([
      "metadata",
      "sessions",
      "metadata",
      "sessions",
      "merge",
      "census",
    ]);
    expect(
      report.samples.every(
        (sample) => sample.outcome === "complete" && sample.rowCount === 1
      )
    ).toBe(true);
    expect(
      report.samples.every(
        (sample) => Number.isFinite(sample.elapsedMs) && sample.elapsedMs >= 0
      )
    ).toBe(true);
    for (const sample of report.samples) {
      expect(Object.keys(sample).sort()).toEqual([
        "elapsedMs",
        "outcome",
        "phase",
        "rowCount",
      ]);
      expect(Object.isFrozen(sample)).toBe(true);
    }
    expect(JSON.stringify(report)).not.toContain("/bin/sleep");
    expect(JSON.stringify(report)).not.toContain("Fri Oct");
    expect(report.dropped).toBe(0);
  }
);

censusTest(
  "phase diagnostics preserve changed-identity refusal without retaining identity or error text",
  async () => {
    const diagnostics = createNativeProcessCensusDiagnostics();
    await standin({ frames: [raw(77), raw(77, 78)] }, async () => {
      await expect(
        readNativeAuthoredProcessCensus(3000, { diagnostics })
      ).rejects.toThrow("identity changed");
    });
    expect(
      diagnostics
        .snapshot()
        .samples.slice(-2)
        .map((sample) => [sample.phase, sample.outcome])
    ).toEqual([
      ["merge", "refused"],
      ["census", "refused"],
    ]);
    expect(JSON.stringify(diagnostics.snapshot())).not.toContain(
      "identity changed"
    );
  }
);

censusTest(
  "diagnostics do not reset the original budget or admit an expired pair",
  async () => {
    const diagnostics = createNativeProcessCensusDiagnostics();
    await standin(
      { frames: [raw(77), raw(77)], expiry: "after-final-pair" },
      async (calls) => {
        await expect(
          readNativeAuthoredProcessCensus(3000, { diagnostics })
        ).rejects.toThrow();
        expect(calls()).toBe(2);
      }
    );
    expect(diagnostics.snapshot().samples.at(-1)?.outcome).toBe("refused");
    expect(
      diagnostics.snapshot().samples.some((sample) => sample.phase === "merge")
    ).toBe(false);
  }
);

/** Rows of interest carry the original PID (123), PGID (123) or SID (123);
 * every other row is foreign. Real `ps` output on a loaded host shows foreign
 * exec, reparent, PGID and live/transient drift between the two bracketing
 * observations in most pairs. */
const execImage = (text: string) => text.replace("/bin/sleep", "/bin/cat");
const transient = (text: string) => text.replace(" S ", " ?N ");
const zombie = (text: string) => text.replace(" S ", " Z ");
const reborn = "Thu Oct 8 12:00:00 2026";
censusTest.each([
  { name: "exec", after: execImage(raw(77)) },
  { name: "live to transient", after: transient(raw(77)) },
  { name: "reparent", after: raw(77).replace(" 45 ", " 1 ") },
  { name: "PGID", after: raw(77, 78) },
])(
  "foreign $name drift between bracketing observations cannot refuse quiescence",
  async ({ after }) => {
    await standin({ frames: [raw(77), after] }, async (calls) => {
      const rows = await readNativeAuthoredProcessCensus(3000, {
        interest: original,
      });
      expect(calls()).toBe(2);
      expect(rows).toHaveLength(1);
      expect(rows[0]?.pid).toBe(77);
      expect(() =>
        requireNativeAuthoredProcessQuiescent(original, rows)
      ).not.toThrow();
    });
    await standin({ frames: [raw(77), after] }, async (calls) => {
      await expect(readNativeAuthoredProcessCensus(3000)).rejects.toThrow(
        "identity changed"
      );
      expect(calls()).toBe(2);
    });
  }
);
censusTest.each([
  { name: "live to zombie", before: raw(77), after: zombie(raw(77)) },
  { name: "new zombie", before: raw(77), after: raw(77) + zombie(raw(79)) },
  { name: "reaped zombie", before: raw(77) + zombie(raw(79)), after: raw(77) },
  {
    name: "orphaned zombie",
    before: zombie(raw(79)),
    after: zombie(raw(79)).replace(" 45 ", " 1 "),
  },
])(
  "foreign $name churn is kept as an unresolved zombie in one pair",
  async ({ before, after }) => {
    await standin({ frames: [before, after] }, async (calls) => {
      const rows = await readNativeAuthoredProcessCensus(3000, {
        interest: original,
      });
      expect(calls()).toBe(2);
      expect(rows.filter((row) => row.state === "zombie")).toHaveLength(1);
      expect(() =>
        requireNativeAuthoredProcessQuiescent(original, rows)
      ).not.toThrow();
    });
  }
);
censusTest.each([
  { name: "PID reuse", before: raw(77), churn: raw(77, 77, reborn) },
  { name: "zombie turning live", before: zombie(raw(77)), churn: raw(77) },
])(
  "foreign $name supersedes the whole pair and needs a fresh stable pair",
  async ({ before, churn }) => {
    await standin(
      { frames: [before, churn, raw(77), raw(77)] },
      async (calls) => {
        const rows = await readNativeAuthoredProcessCensus(3000, {
          interest: original,
        });
        expect(calls()).toBe(4);
        expect(rows.map((row) => row.pid)).toEqual([77]);
      }
    );
    // Expiry after the superseded pair admits no successor child.
    await standin(
      { frames: [before, churn], expiry: "after-final-pair" },
      async (calls) => {
        await expect(
          readNativeAuthoredProcessCensus(3000, { interest: original })
        ).rejects.toThrow();
        expect(calls()).toBe(2);
      }
    );
  }
);
censusTest.each([
  { name: "original PID exec", frames: [raw(123), execImage(raw(123))] },
  {
    name: "group member exec",
    frames: [raw(77, 123), execImage(raw(77, 123))],
  },
  {
    name: "group member transient",
    frames: [raw(77, 123), transient(raw(77, 123))],
  },
  { name: "PGID drift into the group", frames: [raw(77), raw(77, 123)] },
  { name: "PGID drift out of the group", frames: [raw(77, 123), raw(77)] },
  {
    name: "group member PID reuse",
    frames: [raw(77, 123), raw(77, 123, reborn)],
  },
  { name: "original PID reuse", frames: [raw(123), raw(123, 123, reborn)] },
  {
    name: "group member to zombie",
    frames: [raw(77, 123), zombie(raw(77, 123))],
  },
])(
  "row of interest $name still refuses as a changed identity",
  async ({ frames }) => {
    await standin({ frames }, async (calls) => {
      await expect(
        readNativeAuthoredProcessCensus(3000, { interest: original })
      ).rejects.toThrow("identity changed");
      expect(calls()).toBe(2);
    });
  }
);
censusTest(
  "session member drift and unstable zombies of interest still refuse",
  async () => {
    await standin(
      { frames: [raw(77), execImage(raw(77))], foreignSession: true },
      async (calls) => {
        await expect(
          readNativeAuthoredProcessCensus(3000, { interest: original })
        ).rejects.toThrow("identity changed");
        expect(calls()).toBe(2);
      }
    );
    for (const frames of [
      [raw(77), raw(77) + zombie(raw(123))],
      [raw(77) + zombie(raw(79, 123)), raw(77)],
      [raw(77) + zombie(raw(79, 123)), raw(77, 77, reborn)],
    ]) {
      await standin({ frames }, async (calls) => {
        await expect(
          readNativeAuthoredProcessCensus(3000, { interest: original })
        ).rejects.toThrow("unknown or occupied");
        expect(calls()).toBe(2);
      });
    }
  }
);
/** The stand-in fails the SID lookup of PIDs 88, 89 and 90, as macOS does for a
 * process that exits or becomes a zombie between `ps` and `getsid`. Every
 * other PID leads its own session unless `lookups` scripts it. */
const child = (pid: number, parent: number, group = pid) =>
  raw(pid, group).replace(" 45 ", ` ${parent} `);
censusTest.each([
  { name: "before", frames: [raw(88), raw(77)] },
  { name: "after", frames: [raw(77), raw(88)] },
  { name: "repeatedly for one PID", frames: [raw(88), raw(88)] },
  {
    name: "then a live row",
    frames: [raw(77) + raw(86), raw(77) + raw(86)],
    lookups: { 86: [null, 86] },
  },
  {
    name: "in a PGID a stable session leader did not lead",
    frames: [raw(77, 76) + raw(88, 76), raw(77, 76)],
  },
  {
    name: "in a PGID with two known SIDs",
    frames: [raw(77), raw(77) + raw(76, 77) + raw(88, 77)],
    lookups: { 77: [70] },
  },
  {
    name: "in a PGID proven only by the original's SID",
    frames: [raw(77), raw(77) + raw(88, 77)],
    lookups: { 77: [123] },
  },
  {
    name: "for a child of a session leader",
    frames: [raw(77), raw(77) + child(88, 77)],
  },
  {
    name: "for a child of launchd",
    frames: [raw(1), raw(1) + child(88, 1)],
  },
  {
    name: "for a child of an unstable parent",
    frames: [raw(77), raw(77) + child(88, 77)],
    lookups: { 77: [70, 71] },
  },
])(
  "unresolved foreign SID lookup failure $name supersedes without re-listing",
  async ({ frames, lookups }) => {
    const all = [...frames, raw(77), raw(77)];
    await standin({ frames: all, lookups }, async (calls) => {
      const rows = await readNativeAuthoredProcessCensus(3000, {
        interest: original,
      });
      expect(rows.map((row) => row.pid)).toEqual([77]);
      expect(calls()).toBe(4);
    });
  }
);
censusTest.each([
  {
    name: "its incarnation's earlier SID",
    frames: [raw(77) + raw(86), raw(77) + raw(86)],
    lookups: { 86: [60, null] },
    session: "60",
  },
  {
    name: "its PGID in the later listing",
    frames: [raw(77), raw(77) + raw(88, 77)],
    lookups: {},
    session: "77",
  },
  {
    name: "its PGID in the earlier listing",
    frames: [raw(77) + raw(88, 77), raw(77)],
    lookups: { 77: [70] },
    session: "70",
  },
  {
    name: "the PGID a session leader led in the earlier listing",
    frames: [raw(77) + raw(88, 77), raw(77)],
    lookups: {},
    session: "77",
  },
  {
    name: "a parent that never led a session",
    frames: [raw(77), raw(77) + child(88, 77)],
    lookups: { 77: [70] },
    session: "70",
  },
])(
  "foreign SID lookup failure resolved by $name is accepted in one pair",
  async ({ frames, lookups, session }) => {
    await standin({ frames, lookups }, async (calls) => {
      const rows = await readNativeAuthoredProcessCensus(3000, {
        interest: original,
      });
      expect(calls()).toBe(2);
      const resolved = rows.filter((row) => row.pid !== 77);
      expect(resolved.map((row) => row.session)).toEqual([session]);
      expect(() =>
        requireNativeAuthoredProcessQuiescent(original, rows)
      ).not.toThrow();
    });
  }
);
censusTest.each([
  {
    name: "group member, same live",
    frames: [raw(88, 123), raw(88, 123)],
    reason: "same-live-SID-unavailable",
  },
  {
    name: "group member, live to zombie",
    frames: [raw(88, 123), zombie(raw(88, 123))],
    reason: "changed",
  },
  {
    name: "group member, reappeared PID",
    frames: [raw(88, 123), raw(77), raw(88, 123)],
    reason: "PID reappeared",
  },
  {
    name: "original PID, PID reuse",
    frames: [raw(88), raw(88, 88, reborn)],
    reason: "changed",
    pid: 88,
  },
])(
  "row of interest SID lookup failure $name keeps its classified refusal",
  async ({ frames, reason, pid }) => {
    await standin({ frames }, async (calls) => {
      await expect(
        readNativeAuthoredProcessCensus(3000, {
          interest: { ...original, pid: pid ?? original.pid },
        })
      ).rejects.toThrow(reason);
      expect(calls()).toBe(frames.length);
    });
  }
);
censusTest(
  "a disappeared row of interest still becomes a denial fact before a fresh pair",
  async () => {
    await standin(
      { frames: [raw(88, 123), raw(77), raw(77), raw(77)] },
      async (calls) => {
        const rows = await readNativeAuthoredProcessCensus(3000, {
          interest: original,
        });
        expect(rows.map((row) => row.pid)).toEqual([77]);
        expect(calls()).toBe(4);
      }
    );
  }
);
censusTest(
  "foreign SID lookup churn until expiry confers no census",
  async () => {
    const frames = [raw(88), raw(89), raw(90)];
    await standin({ frames, expiry: "churn" }, async (calls) => {
      await expect(
        readNativeAuthoredProcessCensus(3000, { interest: original })
      ).rejects.toThrow();
      expect(calls()).toBe(frames.length);
    });
  }
);
censusTest(
  "recovery quiescence bounds its census to the original's rows of interest",
  async () => {
    // Real read-only boot and image facts; the census itself is synthetic.
    const boot = await readNativeComposeHostBootId();
    const path = await realpath("/bin/sleep");
    const stat = await lstat(path, { bigint: true });
    const image = { path, dev: String(stat.dev), ino: String(stat.ino) };
    const value = parseNativeAuthoredProcessIncarnation({
      ...original,
      uid: process.getuid?.(),
      executable: path,
      boot,
      image,
      selected: image,
    });
    await standin(
      { frames: [`${boot}\n`, raw(77), execImage(raw(77))] },
      async (calls) => {
        const observation = await assertNativeAuthoredProcessQuiescent(
          value,
          () => 3000
        );
        expect(observation).toEqual({
          kind: "no-live-members",
          unresolvedZombies: 0,
        });
        expect(calls()).toBe(3);
      }
    );
    await standin(
      { frames: [`${boot}\n`, raw(77, 123), execImage(raw(77, 123))] },
      async (calls) => {
        await expect(
          assertNativeAuthoredProcessQuiescent(value, () => 3000)
        ).rejects.toThrow("identity changed");
        expect(calls()).toBe(3);
      }
    );
  }
);

// HACK-2797 (seen on a real VM at load 81 to 160): one `ps` observation took
// over a second, so a census pair outran the former fixed 3 s bound and a
// healthy `hack down` refused as unconfirmed. A census now takes as long as the
// host needs within the caller's own budget, which is never renewed.
censusTest(
  "HACK-2797: a loaded host's slow census completes within the caller's budget and still refuses once that budget ends",
  async () => {
    // Four inspector uses of 800 ms: the pair takes 3.2 s of clock time.
    await standin(
      { frames: [raw(77), raw(77)], slowMs: 800 },
      async (calls) => {
        const rows = await readNativeAuthoredProcessCensus(30_000);
        expect(rows.map((row) => row.pid)).toEqual([77]);
        expect(calls()).toBe(2);
      }
    );
    await standin(
      { frames: [raw(77), raw(77)], slowMs: 800 },
      async (calls) => {
        await expect(readNativeAuthoredProcessCensus(3000)).rejects.toThrow();
        expect(calls()).toBe(2);
      }
    );
    // A budget beyond the largest command budget refuses before any child.
    await standin({ frames: [] }, async (calls) => {
      await expect(
        readNativeAuthoredProcessCensus(NATIVE_PROCESS_CENSUS_MAX_MS + 1)
      ).rejects.toThrow();
      expect(calls()).toBe(0);
    });
  }
);
censusTest(
  "HACK-2797: the recovery's quiescence check takes its own budget, not 3 s, on a loaded host",
  async () => {
    const boot = await readNativeComposeHostBootId();
    const path = await realpath("/bin/sleep");
    const stat = await lstat(path, { bigint: true });
    const image = { path, dev: String(stat.dev), ino: String(stat.ino) };
    const value = parseNativeAuthoredProcessIncarnation({
      ...original,
      uid: process.getuid?.(),
      executable: path,
      boot,
      image,
      selected: image,
    });
    await standin(
      { frames: [`${boot}\n`, raw(77), execImage(raw(77))], slowMs: 800 },
      async (calls) => {
        expect(
          await assertNativeAuthoredProcessQuiescent(value, () => 30_000)
        ).toEqual({ kind: "no-live-members", unresolvedZombies: 0 });
        expect(calls()).toBe(3);
      }
    );
  }
);
censusTest(
  "HACK-2797: a stop owner's settlement census takes the budget it is given",
  async () => {
    const child = Bun.spawn(["/bin/sleep", "30"], {
      detached: true,
      stdout: "ignore",
      stderr: "ignore",
    });
    let captured: Awaited<
      ReturnType<typeof captureNativeAuthoredProcessIncarnation>
    >;
    try {
      captured = await captureNativeAuthoredProcessIncarnation({
        pid: child.pid,
        selected: "/bin/sleep",
        remaining: () => 30_000,
      });
    } finally {
      child.kill("SIGKILL");
      await child.exited;
    }
    const boot = await readNativeComposeHostBootId();
    // One observation of 3.5 s of clock time: beyond the former fixed 3 s.
    await standin(
      { frames: [`${boot}\n`, raw(77)], slowMs: 3500 },
      async (calls) => {
        await assertNativeAuthoredOriginalGroupAbsent(captured, () => 30_000);
        expect(calls()).toBe(2);
      }
    );
  }
);

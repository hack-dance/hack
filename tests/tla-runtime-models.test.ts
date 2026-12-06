import { expect, test } from "bun:test";
import {
  runtimeModelControlConfig,
  runtimeModels,
} from "../scripts/lib/tla-runtime-models.ts";

function tlaWitness({
  invariant,
  action = "Next",
  fields,
}: {
  invariant: string;
  action?: string;
  fields: readonly string[];
}): string {
  return `Error: Invariant ${invariant} is violated.\nError: The behavior up to this point is:\nState 2: <${action} line 1>\n${fields.map((field) => `/\\ ${field}`).join("\n")}`;
}

const contracts = runtimeModels.flatMap((model) => [
  { ...model, negative: true },
  ...model.additionalControls.map((control) => ({
    ...control,
    name: `${model.name}/${control.name}`,
  })),
]);
for (const model of contracts) {
  test(`${model.name}: evidence must establish exploration and the intended failure`, () => {
    const positive = `Model checking completed. No error has been found.\n${model.states} distinct states found, 0 states left on queue.`;
    expect(
      model.verify({ negative: false, exitCode: 0, output: positive })
    ).toBe(true);
    expect(
      model.verify({
        negative: false,
        exitCode: 0,
        output: positive.replace(
          String(model.states),
          model.states.toLocaleString("en-US")
        ),
      })
    ).toBe(true);
    for (const output of [
      "",
      positive.replace(`${model.states} distinct`, "999 distinct"),
      positive.replace("0 states left", "1 states left"),
    ]) {
      expect(model.verify({ negative: false, exitCode: 0, output })).toBe(
        false
      );
    }
    if (!model.negative) {
      return;
    }
    const output = tlaWitness(model);
    for (const fields of [
      model.fields,
      ...(model.alternativeWitnesses ?? []),
    ]) {
      // Two TLC trace presentations of the same violating state. Some models
      // have only one transition into it, so vary the reported header here.
      for (const action of ["Next", "AlternativeTransition"]) {
        expect(
          model.verify({
            negative: true,
            exitCode: 12,
            output: tlaWitness({ invariant: model.invariant, action, fields }),
          })
        ).toBe(true);
      }
    }
    for (const exitCode of [null, 0, 1, 124]) {
      expect(model.verify({ negative: true, exitCode, output })).toBe(false);
    }
    for (const invalid of [
      "Parse error",
      output.replace(`Invariant ${model.invariant}`, "Invariant Wrong"),
      output.replace("State 2: <Next line 1>", "State 2: <unterminated"),
      `${output}\nState 3: <Other line 2>\n/\\ unrelated = TRUE`,
      output.replace(
        `/\\ ${model.fields[0]}`,
        "State 3: <Other line 2>\n/\\ unrelated = TRUE\nState 4: <Next line 1>"
      ),
    ]) {
      expect(
        model.verify({ negative: true, exitCode: 12, output: invalid })
      ).toBe(false);
    }
  });
}

test("runtime model config selection rejects paths and arbitrary filenames", () => {
  expect(runtimeModelControlConfig("mixed-completed")).toBe(
    "mixed-completed.cfg"
  );
  for (const name of [
    "../positive",
    "/tmp/control",
    "mixed.cfg",
    "",
    "a".repeat(65),
    "mixed/completed",
    "negative\0",
    "Mixed",
  ]) {
    expect(() => runtimeModelControlConfig(name)).toThrow(
      "Invalid runtime model control name"
    );
  }
});

test("both services can be the final publication counterexample", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "per-service-publication"
  );
  expect(model).toBeDefined();
  const bind = model?.additionalControls.find(
    (entry) => entry.name === "bind-before-commit"
  );
  expect(bind).toBeDefined();
  const recordSecond = tlaWitness({
    invariant: "Safe",
    action: "Record",
    fields: [
      'recorded = {"second"}',
      'child = [first |-> "absent", second |-> "gated"]',
    ],
  });
  const bindSecond = tlaWitness({
    invariant: "Safe",
    action: "Bind",
    fields: [
      'child = [first |-> "absent", second |-> "uncommitted-bind"]',
      "recorded = {}",
    ],
  });
  expect(
    model?.verify({ negative: true, exitCode: 12, output: recordSecond })
  ).toBe(true);
  expect(
    bind?.verify({ negative: true, exitCode: 12, output: bindSecond })
  ).toBe(true);
});

test("persistent enrollment accepts both genuine changed-birth witnesses only", () => {
  const control = runtimeModels
    .find((model) => model.name === "native-persistent-enrollment")
    ?.additionalControls.find((entry) => entry.name === "wrong-birth");
  expect(control).toBeDefined();
  for (const captured of [1, 2]) {
    const output = tlaWitness({
      invariant: "OriginalBirthAtCommit",
      action: "PublishEnrollment",
      fields: [`captured = ${captured}`, "volume = 2", "unsafeCommit = TRUE"],
    });
    expect(control?.verify({ negative: true, exitCode: 12, output })).toBe(
      true
    );
    expect(
      control?.verify({
        negative: true,
        exitCode: 12,
        output: output.replace("volume = 2", "volume = 1"),
      })
    ).toBe(false);
  }
});
test("persistent metadata-alias evidence requires a changed physical volume with unchanged reported identity", () => {
  const control = runtimeModels
    .find((model) => model.name === "native-persistent-enrollment")
    ?.additionalControls.find((entry) => entry.name === "metadata-alias");
  expect(control).toBeDefined();
  if (!control) {
    throw new Error("Missing persistent metadata-alias control.");
  }
  const output = tlaWitness(control);
  expect(control.verify({ negative: true, exitCode: 12, output })).toBe(true);
  for (const invalid of [
    output.replace("actualVolume = 2", "actualVolume = 1"),
    output.replace("reportedMetadata = 1", "reportedMetadata = 2"),
    output.replace("witness = 0", "witness = 1"),
  ]) {
    expect(
      control.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("storage witness controls distinguish missing bytes from foreign metadata", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-storage-witness"
  );
  for (const name of ["missing-witness", "wrong-witness", "foreign-metadata"]) {
    const control = model?.additionalControls.find(
      (entry) => entry.name === name
    );
    expect(control).toBeDefined();
    if (!control) {
      throw new Error("Missing storage witness control");
    }
    const valid = tlaWitness(control);
    expect(
      control.verify({ negative: true, exitCode: 12, output: valid })
    ).toBe(true);
    for (const invalid of [
      valid.replace("enrolled = 1", "enrolled = 0"),
      valid.replace("unsafeStart = TRUE", "unsafeStart = FALSE"),
      valid.replace(
        "/\\ marker =",
        "State 3: <StartWorkload line 2>\n/\\ marker ="
      ),
      `${valid}\nError: unrelated checker failure`,
    ]) {
      expect(
        control.verify({ negative: true, exitCode: 12, output: invalid })
      ).toBe(false);
    }
  }
});

test("storage witness resume and recovery evidence retains read-only authority", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-storage-witness"
  );
  for (const name of [
    "resume-reachable",
    "recovery-reachable",
    "interrupted-missing-reachable",
    "interrupted-matching-reachable",
    "recovery-seed",
  ]) {
    const control = model?.additionalControls.find(
      (entry) => entry.name === name
    );
    expect(control).toBeDefined();
    if (!control) {
      throw new Error("Missing storage witness control");
    }
    const valid = tlaWitness(control);
    expect(
      control.verify({ negative: true, exitCode: 12, output: valid })
    ).toBe(true);
    for (const invalid of [
      valid.replace("seedCapability = FALSE", "seedCapability = TRUE"),
      valid.replace(
        "completionCapability = FALSE",
        "completionCapability = TRUE"
      ),
      valid
        .replace("originalExpected = 1", "originalExpected = 2")
        .replace("expected = 1", "expected = 2"),
      valid.replace(
        "/\\ completionCapability = FALSE",
        "State 3: <Recover line 2>\n/\\ completionCapability = FALSE"
      ),
    ]) {
      expect(
        control.verify({ negative: true, exitCode: 12, output: invalid })
      ).toBe(false);
    }
  }
});

test("interrupted empty witness slot evidence cannot imply enrollment or effects", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-storage-witness"
  );
  const control = model?.additionalControls.find(
    (entry) => entry.name === "empty-intent-refusal-reachable"
  );
  expect(control).toBeDefined();
  if (!control) {
    throw new Error("Missing storage witness control");
  }
  const valid = tlaWitness(control);
  expect(control.verify({ negative: true, exitCode: 12, output: valid })).toBe(
    true
  );
  for (const invalid of [
    valid.replace("intent = TRUE", "intent = FALSE"),
    valid.replace("expected = 0", "expected = 1"),
    valid.replace("enrolled = 0", "enrolled = 1"),
    valid.replace("volumePresent = FALSE", "volumePresent = TRUE"),
    valid.replace("seedWrites = 0", "seedWrites = 1"),
    valid.replace(
      'disposition = "needs-explicit-reconcile"',
      'disposition = "none"'
    ),
  ]) {
    expect(
      control.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("registry ownership control requires live successor deletion in the final state", () => {
  const model = runtimeModels.find((entry) => entry.name === "registry-writer");
  expect(model).toBeDefined();
  const output =
    "Error: Invariant NoLiveOwnershipLoss is violated.\nState 16: <Reap line 72>\n/\\ unsafeReap = TRUE\n/\\ lock = 0\n/\\ guard = 0\n";
  expect(model?.verify({ negative: true, exitCode: 12, output })).toBe(true);
  for (const invalid of [
    output.replace("unsafeReap = TRUE", "unsafeReap = FALSE"),
    output.replace("lock = 0", "lock = 2"),
    output.replace("guard = 0", "guard = 1"),
    output.replace("/\\ lock", "State 17: <Reap line 72>\n/\\ lock"),
  ]) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("missing-lock old-holder witness covers only incomplete repair stages", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "missing-publication-lock"
  );
  const control = model?.additionalControls.find(
    (entry) => entry.name === "old-holder"
  );
  expect(control).toBeDefined();
  const witness = (stage: string) =>
    tlaWitness({
      invariant: "NoUncoordinatedLegacy",
      action: "OldHolderPublish",
      fields: [
        `stage = "${stage}"`,
        'repair = "active"',
        "gate = TRUE",
        "legacyPublished = TRUE",
      ],
    });
  for (const stage of [
    "intent",
    "temp",
    "linked",
    "final",
    "journal",
    "socket",
    "owner",
  ]) {
    expect(
      control?.verify({ negative: true, exitCode: 12, output: witness(stage) })
    ).toBe(true);
  }
  for (const stage of ["absent", "complete", "unknown"]) {
    expect(
      control?.verify({ negative: true, exitCode: 12, output: witness(stage) })
    ).toBe(false);
  }
  const valid = witness("temp");
  for (const invalid of [
    valid.replace('repair = "active"', 'repair = "crashed"'),
    valid.replace("gate = TRUE", "gate = FALSE"),
    valid.replace("legacyPublished = TRUE", "legacyPublished = FALSE"),
    valid.replace("Invariant NoUncoordinatedLegacy", "Invariant Other"),
    valid.replace(
      '/\\ repair = "active"',
      'State 3: <Other line 2>\n/\\ repair = "active"'
    ),
    `Error: unrelated checker failure\n${valid}`,
  ]) {
    expect(
      control?.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("run mapping stays stranded when processes exit after deletion or replacement", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-run-mapping-release"
  );
  const prefix = String.raw`Error: Invariant NoStrandedMapping is violated.
Error: The behavior up to this point is:
State 1: <Initial predicate>
/\ mapping = "held"
/\ procs = TRUE
/\ clean = FALSE
/\ named = TRUE
/\ unsafe = FALSE
/\ home = "present"

State 2: <Delete line 39 of module MappingRelease>
/\ mapping = "held"
/\ procs = TRUE
/\ clean = FALSE
/\ named = TRUE
/\ unsafe = FALSE
/\ home = "deleted"

`;
  const exited = String.raw`/\ mapping = "held"
/\ procs = FALSE
/\ clean = FALSE
/\ named = FALSE
/\ unsafe = FALSE
`;
  const deleted = `${prefix}State 3: <Exit line 57 of module MappingRelease>\n${exited}/\\ home = "deleted"\n`;
  const replaced = String.raw`${prefix}State 3: <Replace line 52 of module MappingRelease>
/\ mapping = "held"
/\ procs = TRUE
/\ clean = FALSE
/\ named = TRUE
/\ unsafe = FALSE
/\ home = "replaced"

State 4: <Exit line 57 of module MappingRelease>
${exited}/\ home = "replaced"
`;
  const verify = (output: string) =>
    model?.verify({ negative: true, exitCode: 12, output });
  expect(verify(deleted)).toBe(true);
  expect(verify(replaced)).toBe(true);
  expect(verify(deleted.replace("procs = FALSE", "procs = TRUE"))).toBe(false);
  expect(
    verify(
      replaced.replace(
        'mapping = "held"\n/\\ procs = FALSE',
        'mapping = "released"\n/\\ procs = FALSE'
      )
    )
  ).toBe(false);
});

test("image batch detects two simultaneous imports at any job positions", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-image-batch"
  );
  const verify = (phase: string, verified: string) =>
    model?.verify({
      negative: true,
      exitCode: 12,
      output: tlaWitness({
        invariant: "Safe",
        action: "Import",
        fields: [`phase = ${phase}`, `verified = ${verified}`],
      }),
    });
  // TLC actually reported the first and third jobs importing instead of the
  // first and second jobs. Another job can also have failed after verification.
  expect(verify('<<"import", "queued", "import", "queued">>', "{1, 3}")).toBe(
    true
  );
  expect(
    verify('<<"import", "failed", "import", "queued">>', "{1, 2, 3}")
  ).toBe(true);
  expect(verify('<<"import", "queued", "ready", "queued">>', "{1, 3}")).toBe(
    false
  );
  expect(verify('<<"import", "queued", "import", "queued">>', "{1}")).toBe(
    false
  );
});

test("dependency refresh detects a replay after an earlier pre-effect retry", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "dependency-auto-refresh"
  );
  const output = tlaWitness({
    invariant: "NoReplayAfterUnconfirmed",
    action: "Start",
    fields: [
      "replayed = TRUE",
      "unconfirmed = TRUE",
      "closed = FALSE",
      'journal = "none"',
      "attempts = 3",
      "retries = 1",
    ],
  });
  const verify = (trace: string) =>
    model?.verify({ negative: true, exitCode: 12, output: trace });
  expect(verify(output)).toBe(true);
  expect(
    verify(output.replace("unconfirmed = TRUE", "unconfirmed = FALSE"))
  ).toBe(false);
  expect(verify(output.replace("attempts = 3", "attempts = 1"))).toBe(false);
});

test("previous-boot HTTPS publisher witness accepts only the two owner-archived stages", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "previous-boot-shared-https"
  );
  expect(model).toBeDefined();
  const common = [
    "intent = TRUE",
    "complete = FALSE",
    "crashed = TRUE",
    "published = TRUE",
    "unsafePublication = TRUE",
  ];
  const witness = (archived: string) =>
    tlaWitness({
      invariant: "NoPrematurePublication",
      action: "Publish",
      fields: [...common, `archived = ${archived}`],
    });
  for (const archived of ['{"owner"}', '{"owner", "socket"}']) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: witness(archived) })
    ).toBe(true);
  }
  for (const archived of ["{}", '{"socket"}']) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: witness(archived) })
    ).toBe(false);
  }
  const valid = witness('{"owner", "socket"}');
  for (const invalid of [
    valid.replace("complete = FALSE", "complete = TRUE"),
    valid.replace("Invariant NoPrematurePublication", "Invariant Other"),
    `${valid}\nError: unrelated checker failure`,
    `Parse error\n${valid}`,
    `Model checking completed. No error has been found.\n${valid}`,
    valid.replace(
      '/\\ archived = {"owner", "socket"}',
      'State 3: <Other line 2>\n/\\ archived = {"owner", "socket"}'
    ),
  ]) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("previous-boot HTTPS archive controls accept only model-derived move witnesses", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "previous-boot-shared-https"
  );
  for (const [name, invariantFields] of [
    [
      "stale-selection",
      [
        "intent = TRUE",
        "selected = 1",
        "version = 2",
        "engine = TRUE",
        'admission = "recovery"',
        "unsafeArchive = TRUE",
      ],
    ],
    [
      "unproved-archive",
      [
        "intent = TRUE",
        "eligible = FALSE",
        "engine = TRUE",
        'admission = "recovery"',
        "unsafeArchive = TRUE",
      ],
    ],
  ] as const) {
    const control = model?.additionalControls.find(
      (entry) => entry.name === name
    );
    expect(control).toBeDefined();
    const witness = (action: string, archived: string) =>
      tlaWitness({
        invariant: "NoUnprovedArchive",
        action,
        fields: [...invariantFields, `archived = ${archived}`],
      });
    for (const action of ["ArchiveOwner", "ArchiveSocket"]) {
      for (const archived of [
        '{"owner"}',
        '{"socket"}',
        '{"owner", "socket"}',
      ]) {
        expect(
          control?.verify({
            negative: true,
            exitCode: 12,
            output: witness(action, archived),
          })
        ).toBe(true);
      }
      for (const archived of ["{}", '{"foreign"}']) {
        expect(
          control?.verify({
            negative: true,
            exitCode: 12,
            output: witness(action, archived),
          })
        ).toBe(false);
      }
    }
    const valid = witness("ArchiveSocket", '{"owner", "socket"}');
    expect(
      control?.verify({
        negative: true,
        exitCode: 12,
        output: valid.replace(
          '/\\ archived = {"owner", "socket"}',
          'State 3: <Other line 2>\n/\\ archived = {"owner", "socket"}'
        ),
      })
    ).toBe(false);
    expect(
      control?.verify({
        negative: true,
        exitCode: 12,
        output: valid.replace("unsafeArchive = TRUE", "unsafeArchive = FALSE"),
      })
    ).toBe(false);
  }
});

test("restart-policy controls accept every reachable first violation only", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "service-restart-policy"
  );
  expect(model).toBeDefined();
  const lateStart = (phase: string) =>
    tlaWitness({
      invariant: "NoIncarnationAfterStop",
      action: "DaemonRestart",
      fields: [
        `phase = "${phase}"`,
        'policy = "armed"',
        'engine = "running"',
        "lateStart = TRUE",
      ],
    });
  for (const [phase, accepted] of [
    ["stopping", true],
    ["stopped", true],
    ["disarmed", false],
    ["retry", false],
    ["serving", false],
  ] as const) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: lateStart(phase) })
    ).toBe(accepted);
  }

  const control = (name: string) =>
    model?.additionalControls.find((entry) => entry.name === name);
  const unprovedTerminal = control("unproved-terminal");
  expect(unprovedTerminal).toBeDefined();
  const terminal = (engine: string) =>
    tlaWitness({
      invariant: "TerminalProof",
      action: "ObserveTerminal",
      fields: [
        'phase = "stopped"',
        `engine = "${engine}"`,
        "cancelled = TRUE",
        "unsafeTerminal = TRUE",
      ],
    });
  for (const [engine, accepted] of [
    ["running", true],
    ["restarting", true],
    ["exited", false],
    ["absent", false],
  ] as const) {
    expect(
      unprovedTerminal?.verify({
        negative: true,
        exitCode: 12,
        output: terminal(engine),
      })
    ).toBe(accepted);
  }
  expect(
    unprovedTerminal?.verify({
      negative: true,
      exitCode: 12,
      output: terminal("restarting").replace(
        "unsafeTerminal = TRUE",
        "unsafeTerminal = FALSE"
      ),
    })
  ).toBe(false);

  const staleGeneration = control("stale-generation");
  expect(staleGeneration).toBeDefined();
  const staleUse = (engine: string, bound: number, phase = "serving") =>
    tlaWitness({
      invariant: "NoStaleIncarnation",
      action: "Use",
      fields: [
        `phase = "${phase}"`,
        `engine = "${engine}"`,
        `bound = ${bound}`,
        "staleUse = TRUE",
      ],
    });
  for (const engine of ["running", "restarting", "exited"]) {
    for (const bound of [1, 2, 3]) {
      // A bound current incarnation that is still running is not stale.
      const accepted = !(engine === "running" && bound === 3);
      expect(
        staleGeneration?.verify({
          negative: true,
          exitCode: 12,
          output: staleUse(engine, bound),
        })
      ).toBe(accepted);
    }
  }
  for (const invalid of [
    staleUse("exited", 0),
    staleUse("exited", 1, "disarmed"),
  ]) {
    expect(
      staleGeneration?.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("build retention accepts the observed image-2 reclaim violation only with a matching reference", () => {
  const model = runtimeModels.find(
    (entry) => entry.name === "native-build-retention"
  );
  expect(model).toBeDefined();
  const output = tlaWitness({
    invariant: "NoReclaimReferenced",
    action: "Reclaim",
    fields: ["refs = {2}", "removed = 2", "fence = FALSE"],
  });
  expect(model?.verify({ negative: true, exitCode: 12, output })).toBe(true);
  for (const invalid of [
    output.replace("refs = {2}", "refs = {1}"),
    output.replace("removed = 2", "removed = 1"),
    output.replace("fence = FALSE", "fence = TRUE"),
  ]) {
    expect(
      model?.verify({ negative: true, exitCode: 12, output: invalid })
    ).toBe(false);
  }
});

test("native-pool-stop https-stopped accepts its stranded finalization after a listener fault only", () => {
  // The B1 factory trace: Listen, Start, OwnerCrash, RecoverRunning, RuntimeDown,
  // OwnerRetire, then ListenerExits as the last step before the dead end.
  const control = runtimeModels
    .find((entry) => entry.name === "native-pool-stop")
    ?.additionalControls?.find((entry) => entry.name === "https-stopped");
  expect(control).toBeDefined();
  const terminal = [
    "faults = 3",
    'pool = "stopped"',
    "boot = 1",
    'https = "records"',
    "fin = TRUE",
    'port = "free"',
    'run = "retained"',
    'owner = "none"',
    "pub = FALSE",
  ];
  const witness = (action: string, fields = terminal) =>
    tlaWitness({ invariant: "NoDeadEnd", action, fields });
  const verify = (output: string) =>
    control?.verify({ negative: true, exitCode: 12, output });
  expect(verify(witness("ListenerExits"))).toBe(true);
  const valid = witness("ListenerExits");
  for (const invalid of [
    // Another dead end is not this control's.
    witness(
      "ListenerExits",
      terminal.map((field) => field.replace("fin = TRUE", "fin = FALSE"))
    ),
    witness(
      "ListenerExits",
      terminal.map((field) =>
        field.replace('pool = "stopped"', 'pool = "running"')
      )
    ),
    witness(
      "ListenerExits",
      terminal.map((field) =>
        field.replace('run = "retained"', 'run = "ready"')
      )
    ),
    valid.replace("Invariant NoDeadEnd", "Invariant NoArchiveOverListener"),
    `${valid}\nError: unrelated checker failure`,
  ]) {
    expect(verify(invalid)).toBe(false);
  }
});

test("config-draft pins its negative controls to one TLC worker and accepts only the intended blind save (HACK-2999)", () => {
  const model = runtimeModels.find((entry) => entry.name === "config-draft");
  expect(model).toBeDefined();
  // Each control's invariant is broken by several traces, and two workers do
  // not report the same one every time.
  expect(model?.negativeWorkers).toBe(1);
  expect(
    model?.additionalControls.map((control) => [control.name, control.workers])
  ).toEqual([
    ["quiet-reload-dirty", 1],
    ["keep-mine-any", 1],
    ["noop-writes", 1],
    ["quit-before-clean", 1],
  ]);
  const saved = (version: number, outsides: number, next: number) =>
    tlaWitness({
      invariant: "NoBlindOverwrite",
      fields: [
        "mine = -3",
        `disk = ${version}`,
        `checked = ${version}`,
        `draft = ${version}`,
        `outsides = ${outsides}`,
        "armed = -1",
        `next = ${next}`,
        `base = ${version}`,
        "chosen = -1",
        "bogus = FALSE",
        "blind = TRUE",
        "edits = 1",
        "outside = -1",
      ],
    });
  const verify = (output: string) =>
    model?.verify({ negative: true, exitCode: 12, output });
  // One worker: an outside write, an edit, then the save.
  expect(verify(saved(3, 1, 4))).toBe(true);
  for (const other of [
    // The final states two workers reported first on a loaded host: the save
    // after an outside delete, after an edit and then an outside write, and
    // one step later after two outside writes.
    saved(2, 1, 3),
    saved(2, 1, 4),
    saved(4, 2, 5),
  ]) {
    expect(verify(other)).toBe(false);
  }
});

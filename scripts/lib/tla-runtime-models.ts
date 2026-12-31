import { verifyFiniteModelResult } from "./tla-result.ts";

type ModelResult = {
  readonly negative: boolean;
  readonly exitCode: number | null;
  readonly output: string;
};
type WitnessFields = readonly string[];
type ModelContract = {
  readonly name: string;
  readonly module: string;
  readonly negativeModule?: string;
  readonly states: number;
  readonly invariant: string;
  readonly fields: WitnessFields;
  readonly alternativeWitnesses?: readonly WitnessFields[];
  /**
   * Requires one TLC worker for the model's own `negative` control, because
   * several traces break its invariant. One worker, now the default for every
   * negative control, makes breadth-first search report the same one each time.
   */
  readonly negativeWorkers?: 1;
  readonly additionalControls?: readonly {
    readonly name: string;
    readonly module?:
      | "TerminalReuse"
      | "MetadataAliasing"
      | "PreReady"
      | "RetainedGuard"
      | "ExecStopWait"
      | "CommandAccept"
      | "ServingExit"
      | "ProofShape";
    readonly negative: boolean;
    readonly states?: number;
    readonly invariant?: string;
    readonly fields?: WitnessFields;
    readonly alternativeWitnesses?: readonly WitnessFields[];
    /**
     * Requires one TLC worker for this control, because other traces also break
     * its invariant. One worker is now the default for every negative control.
     */
    readonly workers?: 1;
  }[];
};

// The two runtime-service clients are symmetric, so a control may show either
// one as the client that breaks the invariant.
type Client = "c1" | "c2";
type ClientFields = (me: Client) => readonly string[];
function pairOf(
  variable: string,
  me: Client,
  mine: string,
  theirs: string
): string {
  const [first, second] = me === "c1" ? [mine, theirs] : [theirs, mine];
  return `${variable} = (c1 :> ${first} @@ c2 :> ${second})`;
}
function runtimeServiceEither(first: ClientFields, ...others: ClientFields[]) {
  return {
    fields: first("c1"),
    alternativeWitnesses: [
      first("c2"),
      ...others.flatMap((fields) => [fields("c1"), fields("c2")]),
    ],
  };
}

// RetainedGuard's two starts are symmetric too: either may be the one that
// boots the pool and either the one that refuses (or, with `retried`, selects
// again and joins).
function retainedGuardEither(
  first: string,
  second: string,
  shared: readonly string[],
  retried = false
) {
  const at = (a: string, b: string, secondRetried: boolean) => [
    `pc = [a |-> "${a}", b |-> "${b}"]`,
    ...shared,
    ...(retried
      ? [
          `retried = [a |-> ${secondRetried ? "FALSE" : "TRUE"}, b |-> ${secondRetried ? "TRUE" : "FALSE"}]`,
        ]
      : []),
  ];
  return {
    fields: at(first, second, true),
    alternativeWitnesses: [at(second, first, false)],
  };
}

// foreground-loss-recovery: a lost restart told `hack down --recover`, then
// `hack up`, whose `hack up` refuses the intent the down could not retire
// (kept, or the lock still held). Shortest while preparing; also once ready.
function pendingRestartRefused(lock: "TRUE" | "FALSE") {
  const at = (lostAt: string) => [
    'outcome = "refused"',
    `lostAt = "${lostAt}"`,
    'kind = "restart"',
    'intent = "cleaned"',
    `lock = ${lock}`,
  ];
  return {
    fields: at("Preparing"),
    alternativeWitnesses: [at("GraphReady")],
  };
}

// Bounds and witnesses are reviewed contracts, not learned from each run.
const laterIncompleteMissingLockStages = [
  "temp",
  "linked",
  "final",
  "journal",
  "socket",
  "owner",
] as const;
const stoppedHttpsWitnessFields = [
  'pool = "stopped"',
  'run = "retained"',
  "fin = TRUE",
  'https = "records"',
  'port = "free"',
  "pub = FALSE",
] as const;
const unconfirmedRefreshReplayFields = [
  "replayed = TRUE",
  "unconfirmed = TRUE",
  "closed = FALSE",
  'journal = "none"',
] as const;
// TLC's two-worker search does not always report the shortest trace: a deeper
// first violation can be checked first. Each multi-root-share control therefore
// accepts exactly the first violations its model can reach, as complete states
// (graph a/b, bound a/b, recordSet, ownerSet, mounted, journal op/p, phase; a set
// is written as its sorted members). The lists were enumerated from each control's
// complete state graph restricted to steps from states that still satisfy the
// invariant. The first entry is the shortest witness.
type SharesFirstViolation = readonly [
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
];
const sharesSet = (members: string): string =>
  `{${[...members].map((member) => `"${member}"`).join(", ")}}`;
const sharesFields = ([
  graphA,
  graphB,
  boundA,
  boundB,
  recordSet,
  ownerSet,
  mounted,
  op,
  p,
  phase,
]: SharesFirstViolation): readonly string[] => [
  `graph = [a |-> "${graphA}", b |-> "${graphB}"]`,
  `recordSet = ${sharesSet(recordSet)}`,
  `journal = [op |-> "${op}", p |-> "${p}"]`,
  `bound = [a |-> "${boundA}", b |-> "${boundB}"]`,
  `phase = "${phase}"`,
  `mounted = ${sharesSet(mounted)}`,
  `ownerSet = ${sharesSet(ownerSet)}`,
];
const sharesWitnesses = ([first, ...others]: readonly [
  SharesFirstViolation,
  ...SharesFirstViolation[],
]) => ({
  fields: sharesFields(first),
  alternativeWitnesses: others.map(sharesFields),
});
const sharesOwnShareViolations = [
  ["none", "live", "none", "a", "a", "a", "a", "idle", "a", "running"],
  ["live", "live", "a", "a", "ab", "ab", "ab", "idle", "a", "running"],
  ["live", "live", "b", "b", "ab", "ab", "ab", "idle", "a", "running"],
  ["live", "live", "a", "a", "a", "a", "a", "idle", "a", "running"],
  ["live", "none", "b", "none", "ab", "ab", "ab", "idle", "a", "running"],
  ["live", "retained", "b", "b", "ab", "ab", "ab", "idle", "a", "running"],
  ["none", "live", "none", "a", "ab", "ab", "ab", "idle", "a", "running"],
  ["retained", "live", "a", "a", "ab", "ab", "ab", "idle", "a", "running"],
  ["retained", "live", "a", "a", "a", "a", "a", "idle", "a", "running"],
] as const;
const sharesUnfencedBootViolations = [
  ["none", "none", "none", "none", "a", "a", "a", "add", "b", "running"],
  ["none", "none", "none", "none", "ab", "ab", "ab", "add", "b", "running"],
  ["none", "none", "none", "none", "ab", "a", "ab", "add", "b", "running"],
  ["none", "none", "none", "none", "ab", "ab", "ab", "remove", "b", "running"],
  ["none", "none", "none", "none", "a", "ab", "a", "remove", "b", "running"],
  ["none", "none", "none", "none", "a", "a", "a", "remove", "b", "running"],
  ["retained", "none", "a", "none", "ab", "ab", "ab", "add", "b", "running"],
  ["retained", "none", "a", "none", "ab", "a", "ab", "add", "b", "running"],
  ["retained", "none", "a", "none", "ab", "ab", "ab", "remove", "b", "running"],
  ["retained", "none", "a", "none", "a", "a", "a", "add", "b", "running"],
  ["retained", "none", "a", "none", "a", "ab", "a", "remove", "b", "running"],
  ["retained", "none", "a", "none", "a", "a", "a", "remove", "b", "running"],
] as const;
const sharesOwnerFirstViolations = [
  ["none", "none", "none", "none", "a", "ab", "", "add", "b", "stopped"],
  ["none", "none", "none", "none", "ab", "a", "", "remove", "b", "stopped"],
  ["retained", "none", "a", "none", "ab", "a", "", "remove", "b", "stopped"],
  ["retained", "none", "a", "none", "a", "ab", "", "add", "b", "stopped"],
] as const;
const sharesReferencedRemovalViolations = [
  ["none", "retained", "none", "b", "a", "ab", "", "remove", "b", "stopped"],
  ["retained", "retained", "a", "b", "a", "ab", "", "remove", "b", "stopped"],
] as const;
// TLC's two-worker search does not always report the shortest trace, so the
// restart-policy controls accept every first violation the model can reach.
// A stale use is a bound incarnation that is older than the current one, or
// equal to it while the engine is no longer running.
const restartPolicyStaleUses = [
  { engine: "restarting", bound: 1 },
  { engine: "exited", bound: 1 },
  { engine: "running", bound: 1 },
  { engine: "restarting", bound: 2 },
  { engine: "exited", bound: 2 },
  { engine: "running", bound: 2 },
  { engine: "restarting", bound: 3 },
  { engine: "exited", bound: 3 },
] as const;
// StartGraph's ghost flags: the whole record names every unsafe step taken,
// so a control cannot pass on a violation its guard removal did not cause.
type StartGraphFlag = "start" | "publish" | "replace" | "return";
const startGraphBad = (...flags: readonly StartGraphFlag[]): string =>
  `bad = [${(["start", "publish", "replace", "return"] as const)
    .map((key) => `${key} |-> ${flags.includes(key) ? "TRUE" : "FALSE"}`)
    .join(", ")}]`;
const contracts: readonly ModelContract[] = [
  {
    name: "candidate-selection",
    module: "CandidateSelection",
    states: 138,
    invariant: "PinnedRetained",
    fields: ["bundles = {2}", "selected = 1", 'writer = "published"'],
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "cleanup-negative",
        negative: true,
        invariant: "ListedStageRetained",
        fields: ["staged = FALSE", "listed = TRUE", 'snapshot = "launch"'],
      },
      {
        name: "retry-negative",
        negative: true,
        invariant: "VerifiedSelection",
        fields: ['retry = "mismatch"', "selected = 2", 'writer = "done"'],
        workers: 1,
      },
      {
        name: "retry-reachable",
        negative: true,
        invariant: "NoRetryCommit",
        fields: ['retry = "match"', "selected = 2", 'writer = "done"'],
        workers: 1,
      },
    ],
  },
  {
    name: "update-backups",
    module: "UpdateBackups",
    states: 152,
    invariant: "KeepOnlyCopy",
    fields: [
      'live = "nested"',
      'copy = "removed"',
      'step = "done"',
      'receipt = "expired"',
    ],
    additionalControls: [
      {
        name: "presence",
        negative: true,
        invariant: "KeepOnlyCopy",
        fields: [
          'live = "link"',
          'copy = "removed"',
          'step = "done"',
          'receipt = "expired"',
        ],
      },
      {
        name: "identity",
        negative: true,
        invariant: "KeepReplacement",
        fields: [
          'live = "valid"',
          'copy = "foreignRemoved"',
          'step = "done"',
          'receipt = "expired"',
        ],
      },
      {
        name: "expiry-reachable",
        negative: true,
        invariant: "NoExpiry",
        fields: [
          'live = "valid"',
          'copy = "removed"',
          'step = "done"',
          'receipt = "expired"',
        ],
      },
      {
        name: "restore-reachable",
        negative: true,
        invariant: "NoRestoreRetry",
        fields: [
          'live = "valid"',
          'copy = "restored"',
          'step = "kept"',
          'receipt = "displaced"',
          "retried = TRUE",
        ],
      },
    ],
  },
  {
    name: "native-upgrade-home",
    module: "UpgradeHome",
    states: 219,
    invariant: "RetainsMapping",
    fields: ["selected = 3", "pending = 0"],
    alternativeWitnesses: [["selected = 4", "pending = 0"]],
    additionalControls: [
      {
        name: "creator-agent",
        negative: true,
        invariant: "BootMatchesReader",
        fields: ["selected = 2", "saved = 3", "staged = 3"],
        alternativeWitnesses: [["selected = 2", "saved = 4", "staged = 4"]],
      },
    ],
  },
  {
    name: "candidate-engine",
    module: "CandidateEngine",
    states: 204,
    invariant: "Preserve",
    fields: ['pin = "auto"', 'evidence = "volume"', 'engine = "native"'],
    additionalControls: [
      {
        name: "unknown",
        negative: true,
        fields: ['pin = "auto"', 'evidence = "unknown"', 'engine = "native"'],
      },
      {
        name: "home",
        negative: true,
        fields: [
          'pc = "Bound"',
          "managed = TRUE",
          'engine = "native"',
          'home = "caller"',
        ],
      },
      {
        name: "retry",
        negative: true,
        fields: ['first = "native"', 'engine = "compose"'],
      },
    ],
  },
  {
    name: "standard-engine",
    module: "StandardEngine",
    states: 443,
    invariant: "Preserve",
    negativeWorkers: 1,
    fields: ['pin = "auto"', 'docker = "unknown"', 'pc = "Bound"'],
    additionalControls: [
      {
        name: "offline",
        negative: true,
        fields: [
          'pin = "auto"',
          "capable = FALSE",
          "viable = FALSE",
          'engine = "compose"',
        ],
      },
      {
        name: "state",
        negative: true,
        fields: ['local = "home"', 'docker = "absent"', 'engine = "compose"'],
        alternativeWitnesses: [
          ['local = "project"', 'docker = "absent"', 'engine = "compose"'],
        ],
      },
      {
        name: "retry",
        negative: true,
        fields: ['dispatched = "native"', 'engine = "compose"'],
      },
    ],
  },
  {
    name: "native-pool-layout",
    module: "PoolLayout",
    states: 38,
    invariant: "LayoutPreserved",
    fields: ['owner = "legacy"', 'initial = "compact"', "refused = TRUE"],
  },
  {
    name: "interrupted-pool-create",
    module: "InterruptedCreate",
    states: 8164,
    invariant: "NoRecoverUnderProcess",
    fields: ["recovered = TRUE", "activeBinary = FALSE"],
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "cleanup-before-foreign-check",
        negative: true,
        invariant: "NoForeignCleanup",
        fields: [
          'originalRow = "foreign"',
          'originalDirectory = "empty"',
          'directory = "absent"',
        ],
        workers: 1,
      },
      {
        name: "recovered-down-reachable",
        negative: true,
        invariant: "NoRecoveredDown",
        fields: ['pc = "stopped"', "recovered = TRUE"],
        workers: 1,
      },
      {
        name: "fresh-up-reachable",
        negative: true,
        invariant: "NoFreshCreate",
        fields: ['pc = "create"', "recovered = FALSE", 'originalRow = "none"'],
        workers: 1,
      },
      {
        name: "legacy-census-gated",
        negative: true,
        fields: ['proc = "legacy"', "legacyBinary = FALSE", "recovered = TRUE"],
        workers: 1,
      },
      {
        name: "auto-recover-non-legacy",
        negative: true,
        invariant: "NoAutoRecoverNonLegacy",
        fields: [
          'originalRow = "none"',
          "automatic = TRUE",
          "recovered = TRUE",
        ],
        workers: 1,
      },
      {
        name: "recover-ignores-machine-dir",
        negative: true,
        invariant: "NoDeadEnd",
        fields: ['pc = "committed"', 'directory = "empty"'],
        workers: 1,
      },
      {
        name: "delete-forced-nonempty",
        negative: true,
        invariant: "NoDataLoss",
        fields: ['originalDirectory = "partial"', 'directory = "absent"'],
        alternativeWitnesses: [
          ['originalDirectory = "symlink"', 'directory = "absent"'],
        ],
        workers: 1,
      },
    ],
  },
  {
    name: "project-remote-selection",
    module: "ProjectRemoteSelection",
    states: 11,
    invariant: "TeardownUsesStartedTarget",
    fields: ['hook = "pending"', 'started = "none"', 'record = "none"'],
    additionalControls: [
      {
        name: "stale-negative",
        negative: true,
        invariant: "ActiveLabelWins",
        fields: ["stale = TRUE", 'label = "qa"', 'hook = "none"'],
      },
    ],
  },
  {
    name: "guest-execution",
    module: "GuestAgent",
    states: 6860,
    invariant: "ResultBeforeRelease",
    fields: ['job = "released"', 'saved = "none"'],
    additionalControls: [
      {
        name: "unclean-restart",
        negative: true,
        invariant: "NoOrphan",
        fields: ['agent = "online"', "survivor = TRUE", "epoch = 1"],
      },
      {
        name: "wait-eof",
        negative: true,
        invariant: "TerminalReleasable",
        fields: ['job = "exit37"', 'saved = "exit37"', "writerOpen = TRUE"],
      },
      {
        name: "duplicate",
        negative: true,
        invariant: "StartedOnce",
        fields: ["starts = <<2, 0>>", "id = 1"],
      },
      {
        name: "record-running",
        negative: true,
        invariant: "SavedOutcome",
        fields: ['belief = "running"', 'saved = "running"'],
      },
    ],
  },
  {
    name: "project-prerequisites",
    module: "ProjectPrerequisites",
    states: 13,
    invariant: "CheckedBeforeHooks",
    fields: ['phase = "allowed"', "checked = FALSE", "loggedIn = TRUE"],
  },
  {
    name: "autostart-start-stop",
    module: "StartStop",
    states: 41,
    invariant: "NoStartAfterSuccessfulDown",
    fields: [
      'holder = "none"',
      "paused = TRUE",
      'child = "started"',
      "running = TRUE",
      'down = "done"',
      "lateStart = TRUE",
    ],
  },
  {
    name: "lifecycle-controller",
    module: "LifecycleController",
    states: 21,
    invariant: "NoAdoptedStop",
    fields: [
      "unsafeStop = TRUE",
      "epoch = 2",
      "creatorEpoch = 1",
      "adopted = TRUE",
      'stage = "Aborted"',
    ],
    additionalControls: [
      {
        name: "pending",
        negative: true,
        invariant: "DurableBeforeLaunch",
        fields: [
          "unsafeLaunch = TRUE",
          "pending = FALSE",
          "live = TRUE",
          'stage = "AwaitReply"',
        ],
      },
    ],
  },
  {
    name: "lifecycle-supervisor",
    module: "LifecycleSupervisor",
    states: 426,
    invariant: "NoDuplicate",
    fields: ["duplicate = TRUE", "live = TRUE", "durable = TRUE"],
    additionalControls: [
      {
        name: "sid-reuse",
        negative: true,
        invariant: "NoForeignSignal",
        fields: [
          'identity = "sid-reused"',
          "unsafeSignal = TRUE",
          "guard = FALSE",
        ],
      },
      {
        name: "witness-loss",
        negative: true,
        invariant: "RecoveryAuthorityRetained",
        fields: ["snapshot = FALSE", "witness = FALSE", "live = TRUE"],
      },
    ],
  },
  {
    name: "env-migration",
    module: "Migration",
    states: 74,
    invariant: "NoSameRunCleanup",
    fields: [
      'phase = "apply"',
      "legacy = FALSE",
      "snapshot = TRUE",
      "separate = FALSE",
      "published = 0",
      "recorded = 0",
      "complete = FALSE",
      "runProof = FALSE",
    ],
    additionalControls: [
      {
        name: "stale-repair-proof",
        negative: true,
        invariant: "FreshRunProof",
        fields: [
          'phase = "apply"',
          "complete = FALSE",
          "runProof = TRUE",
          "snapshot = TRUE",
          "legacy = TRUE",
          "deferred = FALSE",
        ],
      },
    ],
  },
  {
    // HACK-2188: without resume, a rerun refuses a restore that was only
    // interrupted after moving the step's output aside.
    name: "upgrade-restore",
    module: "Restore",
    states: 613,
    invariant: "InterruptedRestoreResumes",
    fields: [
      'target = "none"',
      'aside = <<"S">>',
      'outcome = "conflict"',
      'phase = "idle"',
      "force = FALSE",
    ],
    additionalControls: [
      {
        // Review of HACK-2188: when a completed restore keeps the step
        // output keyed, a plain rerun after the user deletes the restored
        // file adopts it and recreates the path without overwrite.
        name: "kept-keys",
        negative: true,
        invariant: "DeletionKept",
        fields: [
          "emptied = TRUE",
          'outcome = "restored"',
          "force = FALSE",
          'aside = <<"S">>',
          "consumed = 0",
        ],
      },
    ],
  },
  {
    name: "interactive-session",
    module: "Session",
    states: 459,
    invariant: "NoReplay",
    fields: [
      'stage = "started"',
      "starts = 2",
      "recorded = TRUE",
      "intent = TRUE",
      "capable = FALSE",
    ],
    additionalControls: [
      {
        name: "failed-inspect",
        negative: true,
        invariant: "RetiredWithProof",
        fields: [
          'stage = "retired"',
          "inspectFailed = TRUE",
          "exitedValidated = FALSE",
          "stopped = FALSE",
          "absent = FALSE",
        ],
      },

      {
        name: "eof-retirement",
        negative: true,
        invariant: "RetiredWithProof",
        fields: [
          'stage = "retired"',
          "ended = TRUE",
          "stopped = FALSE",
          "absent = FALSE",
        ],
      },
      {
        name: "wrong-boot",
        negative: true,
        invariant: "RetiredWithProof",
        fields: [
          'stage = "retired"',
          'boot = "replacement"',
          "replacementStopped = TRUE",
          "stopped = FALSE",
          "absent = FALSE",
        ],
      },
    ],
  },
  {
    name: "interactive-envelope",
    module: "Envelope",
    states: 15,
    invariant: "NoRestoreOverPrivate",
    fields: ['stage = "failed"', "pending = 2", "echo = TRUE", "ack = FALSE"],
    alternativeWitnesses: [
      ['stage = "failed"', "pending = 1", "echo = TRUE", "ack = FALSE"],
    ],
  },
  {
    name: "shutdown-rebase",
    module: "ShutdownRebase",
    states: 43,
    invariant: "StopAdmitted",
    fields: ['phase = "running"', "archived = TRUE"],
    additionalControls: [
      {
        name: "absence",
        negative: true,
        invariant: "NoUnprovenPrune",
        fields: ["unsafePrune = TRUE", 'phase = "repaired"'],
      },
    ],
  },
  {
    name: "shutdown-receipt",
    module: "ShutdownReceipt",
    states: 16,
    invariant: "CleanupAdmitsRestore",
    fields: [
      'phase = "Refused"',
      'receiptId = "none"',
      'shutdownId = "original"',
      'compute = "absent"',
    ],
    additionalControls: [
      {
        name: "reachability",
        negative: true,
        invariant: "NeverRestored",
        fields: [
          'phase = "Restored"',
          'receiptId = "original"',
          'shutdownId = "original"',
          'compute = "absent"',
        ],
      },
    ],
  },
  {
    name: "native-plan-reconcile",
    module: "Reconcile",
    states: 747_656,
    invariant: "NoForeignAttach",
    fields: ["foreignAttach = TRUE", "unrecordedAttach = FALSE"],
    additionalControls: [
      {
        name: "replacement",
        negative: true,
        invariant: "AttachSelected",
        fields: ["unrecordedAttach = TRUE", "foreignAttach = FALSE"],
      },
      {
        name: "drop-orphans",
        negative: true,
        invariant: "RetainedDataRecorded",
        fields: ["lostData = TRUE", "foreignAttach = FALSE"],
      },
    ],
  },
  {
    name: "native-cache-reconcile",
    module: "CacheReconcile",
    states: 2208,
    invariant: "UnrelatedEditKeepsCache",
    fields: ["needlessRebuild = TRUE", "staleMounted = FALSE"],
    additionalControls: [
      {
        name: "stale",
        negative: true,
        invariant: "CacheMatchesInputs",
        fields: ["staleMounted = TRUE", "needlessRebuild = FALSE"],
      },
      {
        name: "data-as-cache",
        negative: true,
        invariant: "NoDataAsCache",
        fields: ["dataMounted = TRUE", "staleMounted = FALSE"],
      },
      {
        name: "poison",
        negative: true,
        invariant: "NoForeignWrites",
        fields: ["foreignMounted = TRUE", "staleMounted = FALSE"],
      },
    ],
  },
  {
    name: "pre-ready-retirement",
    module: "Retirement",
    states: 10_965,
    invariant: "Safe",
    fields: ["unsafeSettlement = TRUE", "stopRequested = TRUE"],
    additionalControls: [
      {
        name: "unproved-removal",
        negative: true,
        fields: ["unsafeRemoval = TRUE", "stopRequested = TRUE"],
      },
      {
        name: "stale-inputs",
        negative: true,
        fields: ["unsafeFreshness = TRUE", "stopRequested = TRUE"],
      },
      {
        name: "foreign-session",
        negative: true,
        fields: ["unsafeSession = TRUE", "stopRequested = TRUE"],
      },
      {
        name: "stale-claim",
        negative: true,
        fields: ["unsafeClaim = TRUE", "stopRequested = TRUE"],
      },
      {
        name: "unconfirmed-host-exit",
        negative: true,
        fields: ["unsafeRetire = TRUE", "retired = TRUE"],
      },
      { name: "liveness", negative: false, states: 395 },
    ],
  },
  {
    name: "native-persistent-enrollment",
    module: "Enrollment",
    states: 38,
    invariant: "NoExistingAdoption",
    fields: ['phase = "created"', "volume = 2", "unsafeAdoption = TRUE"],
    additionalControls: [
      {
        name: "metadata-alias",
        module: "MetadataAliasing",
        negative: true,
        invariant: "NoAliasedMatch",
        fields: [
          "actualVolume = 2",
          "reportedMetadata = 1",
          "capturedMetadata = 1",
          "witness = 0",
          "expectedWitness = 1",
          "matched = TRUE",
        ],
      },
      {
        name: "wrong-birth",
        negative: true,
        invariant: "OriginalBirthAtCommit",
        fields: ["captured = 1", "volume = 2", "unsafeCommit = TRUE"],
        alternativeWitnesses: [
          ["captured = 2", "volume = 2", "unsafeCommit = TRUE"],
        ],
      },
      {
        name: "pending-read",
        negative: true,
        invariant: "NoPendingMatch",
        fields: ['record = "pending"', "matched = TRUE", "unsafeRead = TRUE"],
      },
      {
        name: "retire-data",
        negative: true,
        invariant: "RetirementPreservesData",
        fields: ["run = 2", "volume = 0", "unsafeRetirement = TRUE"],
      },
    ],
  },
  {
    name: "direct-gc",
    module: "DirectGC",
    states: 21,
    invariant: "Preserve",
    fields: ['launch = "selecting"', "parent = FALSE", "disk = FALSE"],
  },
  {
    name: "direct-build",
    module: "DirectBuild",
    states: 584,
    invariant: "Preserve",
    fields: ['pc = "pool"', 'verdict = "no"', 'owner = "idle"'],
    alternativeWitnesses: [['pc = "pool"', 'verdict = "no"', 'owner = "live"']],
    additionalControls: [
      {
        name: "unknown",
        negative: true,
        fields: ['pc = "pool"', 'verdict = "unknown"'],
      },
      {
        name: "live",
        negative: true,
        fields: ['owner = "live"', 'worker = "running"'],
      },
      {
        name: "invalid",
        negative: true,
        fields: ['cache = "invalid"', 'worker = "running"'],
      },
      ...["base", "missing"].map((name) => ({
        name,
        negative: true,
        fields: ['pc = "verify"', `cache = "${name}"`, "published = FALSE"],
      })),
      {
        name: "exit",
        negative: true,
        fields: ['worker = "unconfirmed"', "imported = TRUE"],
      },
      ...["incomplete", "config", "manifest", "projection"].map((name) => ({
        name,
        negative: true,
        fields: [`result = "${name}"`, "imported = TRUE"],
      })),
      {
        name: "orphan",
        negative: true,
        fields: ['pc = "verify"', "retry = TRUE", "published = FALSE"],
      },
      ...["disk", "source", "execution"].map((name) => ({
        name,
        negative: true,
        fields: ['pc = "launch"', `changed = "${name}"`],
      })),
      {
        name: "repair",
        negative: true,
        invariant: "Repair",
        fields: [
          'pc = "launch"',
          'owner = "idle"',
          'cache = "missing"',
          "retry = TRUE",
          "published = TRUE",
        ],
      },
      {
        name: "restored",
        negative: true,
        invariant: "Restored",
        fields: [
          'pc = "launch"',
          'cache = "hit"',
          "retry = TRUE",
          "published = FALSE",
        ],
      },
      {
        name: "restart",
        negative: true,
        invariant: "Restart",
        fields: [
          'pc = "launch"',
          'owner = "live"',
          'cache = "hit"',
          'worker = "none"',
        ],
      },
      {
        name: "fallback",
        negative: true,
        invariant: "Fallback",
        fields: ['pc = "pool"', 'owner = "fresh"', 'verdict = "no"'],
      },
    ],
  },
  {
    name: "direct-pull",
    module: "DirectPull",
    states: 542,
    invariant: "Preserve",
    fields: ['pc = "success"', "verified = TRUE", 'published = "none"'],
    alternativeWitnesses: [
      ['pc = "success"', "verified = TRUE", 'published = "old"'],
    ],
    additionalControls: [
      {
        name: "unverified",
        negative: true,
        fields: ['pc = "visible"', "verified = FALSE"],
      },
      {
        name: "lock",
        negative: true,
        fields: ['pc = "visible"', "owner = FALSE"],
      },
      {
        name: "stale",
        negative: true,
        fields: ['pc = "visible"', 'attempt = "retry"', 'published = "first"'],
      },
      {
        name: "erase",
        negative: true,
        fields: ['pc = "failed"', 'original = "old"', 'published = "none"'],
      },
      {
        name: "rollback",
        negative: true,
        fields: ['pc = "unknown"', 'published = "none"'],
        alternativeWitnesses: [['pc = "unknown"', 'published = "old"']],
      },
      {
        name: "pending",
        negative: true,
        fields: ['pending = "first"', 'chosen = "first"', 'at = "pending"'],
        alternativeWitnesses: [
          ['pending = "first"', 'chosen = "first"', 'at = "failed"'],
        ],
        workers: 1,
      },
      {
        name: "archive",
        negative: true,
        fields: ["valid = FALSE", 'answer = "old"'],
        alternativeWitnesses: [
          ["valid = FALSE", 'answer = "first"'],
          ["valid = FALSE", 'answer = "retry"'],
        ],
      },
      {
        name: "rebind",
        negative: true,
        fields: ["crossed = TRUE", 'chosen = "old"', 'answer = "first"'],
        alternativeWitnesses: [
          ["crossed = TRUE", 'chosen = "old"', 'answer = "retry"'],
        ],
      },
      {
        name: "cold",
        negative: true,
        invariant: "Cold",
        fields: ['original = "none"', 'at = "success"', 'answer = "first"'],
      },
      {
        name: "interrupted",
        negative: true,
        invariant: "Interrupted",
        fields: [
          'pc = "failed"',
          'at = "failed"',
          'pending = "first"',
          'answer = "old"',
        ],
      },
      {
        name: "retried",
        negative: true,
        invariant: "Retried",
        fields: ['at = "success"', 'answer = "retry"'],
      },
      {
        name: "lost",
        negative: true,
        invariant: "Lost",
        fields: ['at = "unknown"', 'answer = "first"'],
      },
      {
        name: "earlier",
        negative: true,
        invariant: "Earlier",
        fields: ['pc = "success"', "crossed = TRUE", 'answer = "old"'],
      },
    ],
  },
  {
    name: "direct-rollback",
    module: "DirectRollback",
    states: 1282,
    invariant: "Preserve",
    fields: ['pc = "cancel"', 'kind = "writer"', 'db = "probing"'],
    additionalControls: [
      {
        name: "reader",
        negative: true,
        fields: ['pc = "drain"', 'kind = "reader"'],
      },
      {
        name: "renew",
        negative: true,
        fields: ['pc = "drain"', "age = 1", "limit = 3"],
      },
      {
        name: "dispatch",
        negative: true,
        fields: ['pc = "joined"', "late = TRUE", 'api = "ready"'],
      },
      {
        name: "restart",
        negative: true,
        fields: ['pc = "pending"', 'kind = "restart"'],
      },
      {
        name: "replace",
        negative: true,
        fields: ['pc = "pending"', "primary = FALSE"],
      },
      {
        name: "interrupt",
        negative: true,
        fields: ['pc = "pending"', "interrupt = TRUE"],
      },
      {
        name: "expire",
        negative: true,
        workers: 1,
        fields: ['pc = "pending"', "age = 1", "limit = 1"],
      },
      {
        name: "order",
        negative: true,
        fields: ['pc = "pending"', 'sent = "db"', 'api = "ready"'],
      },
      {
        name: "refresh",
        negative: true,
        workers: 1,
        fields: ['pc = "stop"', "age = 0", "limit = 2"],
      },
      {
        name: "mask",
        negative: true,
        fields: ['pc = "stop"', 'result = "stop error"', "primary = FALSE"],
      },
      {
        name: "omit",
        negative: true,
        fields: ['pc = "done"', 'db = "ready"', "primary = TRUE"],
      },
      {
        name: "recovered",
        negative: true,
        invariant: "Recovered",
        fields: ['pc = "done"', "late = TRUE", 'db = "answered"'],
      },
      {
        name: "expired",
        negative: true,
        invariant: "Expired",
        fields: [
          'pc = "done"',
          "age = 2",
          "limit = 3",
          "budget = 4",
          'db = "unknown"',
          "late = FALSE",
        ],
      },
      {
        name: "lost",
        negative: true,
        invariant: "Lost",
        fields: [
          'pc = "done"',
          "late = TRUE",
          'db = "unknown"',
          "primary = FALSE",
        ],
      },
    ],
  },
  {
    name: "direct-stop",
    module: "DirectStop",
    states: 1153,
    invariant: "Preserve",
    fields: ['pc = "stopped"', 'before = "bound"', 'reply = "empty"'],
    additionalControls: [
      {
        name: "name",
        negative: true,
        fields: ['pc = "stopped"', 'reply = "foreign"'],
      },
      {
        name: "partial",
        negative: true,
        fields: ['pc = "stopped"', 'reply = "partial"'],
      },
      ...["unknown", "residual"].map((name) => ({
        name,
        negative: true,
        fields: ['pc = "stopped"', `after = "${name}"`],
      })),
      ...["owner", "lock", "session", "finalizer", "ledger"].map((name) => ({
        name,
        negative: true,
        fields: ["unsafe = TRUE", `lost = "${name}"`],
      })),
      {
        name: "wait",
        negative: true,
        fields: ["unsafe = TRUE", "ledger = TRUE"],
      },
      {
        name: "erase",
        negative: true,
        fields: ['pc = "retry"', "ledger = FALSE"],
      },
      {
        name: "replay",
        negative: true,
        fields: ['pc = "release"', "effects = 2"],
      },
      {
        name: "premature",
        negative: true,
        fields: ['pc = "retry"', "idle = TRUE", "live = FALSE"],
      },
      {
        name: "reachable",
        negative: true,
        invariant: "Recovered",
        fields: [
          'pc = "cleared"',
          'before = "provisional"',
          'reply = "empty"',
          "retryAt = 1",
        ],
      },
      {
        name: "running-reachable",
        negative: true,
        invariant: "RunningRecovered",
        fields: [
          'pc = "cleared"',
          'before = "bound"',
          "live = TRUE",
          "retryAt = 2",
        ],
      },
    ],
  },
  {
    name: "proxy-upload",
    module: "ProxyUpload",
    states: 19,
    invariant: "Preserve",
    fields: ['phase = "done"', 'reply = "sent"', "unread = 2"],
    additionalControls: [
      {
        name: "early",
        negative: true,
        fields: ['phase = "drain"', 'reply = "pending"'],
      },
      {
        name: "renew",
        negative: true,
        fields: ['phase = "drain"', "age = 1", "deadline = 3"],
      },
      {
        name: "idle",
        negative: true,
        fields: ['phase = "drain"', "age = 2", "deadline = 2"],
      },
      {
        name: "eof-reachable",
        negative: true,
        invariant: "NoCleanDrain",
        fields: ['phase = "done"', "age = 1", "unread = 0", "deadline = 2"],
      },
      {
        name: "expiry-reachable",
        negative: true,
        invariant: "NoIdleExpiry",
        fields: ['phase = "expired"', "age = 2", "unread = 2"],
      },
    ],
  },
  {
    name: "native-storage-reopen",
    module: "StorageReopen",
    states: 100,
    invariant: "Preserve",
    fields: ['phase = "verified"', 'problem = "disk"'],
    additionalControls: [
      ...[
        "pool",
        "origin",
        "consumer",
        "pending",
        "birth",
        "root",
        "witness",
        "lease",
        "record",
        "pin",
      ].map((name) => ({
        name,
        negative: true,
        fields: [
          'phase = "verified"',
          `problem = "${name === "pin" ? "origin" : name}"`,
        ],
      })),
      {
        name: "rewrite",
        negative: true,
        fields: ['phase = "inspect"', "ownerBoot = 2"],
      },
      {
        name: "stale",
        negative: true,
        fields: ['phase = "pin"', "boot = 2", "runBoot = 1"],
      },
      {
        name: "reachable",
        negative: true,
        invariant: "ReopenedTwice",
        fields: [
          'phase = "verified"',
          "ownerBoot = 1",
          "runBoot = 3",
          "boot = 3",
        ],
      },
    ],
  },
  {
    name: "native-frontend-recovery",
    module: "Recovery",
    states: 1752,
    invariant: "NoUnreservedPromotion",
    fields: [
      "unsafePromotion = TRUE",
      'stage = "promoted"',
      "savedNext = 0",
      "pending = 0",
    ],
    additionalControls: [
      {
        name: "pre-ready-positive",
        module: "PreReady",
        negative: false,
        states: 160,
      },
      {
        name: "pre-ready-negative",
        module: "PreReady",
        negative: true,
        invariant: "OnlySettledCleanup",
        fields: ["unsafeCleanup = TRUE", "intent = TRUE", "removed = TRUE"],
      },
      {
        name: "pre-ready-release",
        module: "PreReady",
        negative: true,
        invariant: "ReleaseRecorded",
        fields: ["unsafeRelease = TRUE", "release = FALSE", 'owner = "none"'],
      },
      {
        name: "pre-ready-replay",
        module: "PreReady",
        negative: true,
        invariant: "NoReplay",
        fields: [
          "starts = 2",
          "intent = TRUE",
          "complete = FALSE",
          "files = FALSE",
        ],
      },
      {
        name: "live-launcher-recovery",
        negative: true,
        invariant: "NoLiveLauncherRecovery",
        fields: [
          'launcherRecovery = "unsafe"',
          "launcherAlive = FALSE",
          "alive = TRUE",
        ],
      },
      {
        name: "live-launcher-refusal-reachable",
        negative: true,
        invariant: "NeverLiveLauncherRefusal",
        fields: [
          'launcherRecovery = "refused"',
          "launcherAlive = FALSE",
          "alive = TRUE",
        ],
      },
      {
        name: "uncommitted-release",
        negative: true,
        invariant: "NoUncommittedAbsence",
        fields: [
          "unsafeAbsence = TRUE",
          'stage = "empty"',
          "release = FALSE",
          "owner = 0",
        ],
      },
      {
        name: "revoked-authority",
        negative: true,
        invariant: "NoUnissuedEffect",
        fields: [
          "unsafeEffect = TRUE",
          "active = FALSE",
          "binding = 1",
          "progress = 1",
        ],
        alternativeWitnesses: [
          [
            "unsafeEffect = TRUE",
            "active = FALSE",
            "binding = 1",
            "progress = 2",
          ],
          [
            "unsafeEffect = TRUE",
            "active = FALSE",
            "binding = 1",
            "progress = 3",
          ],
        ],
      },
      {
        name: "changed-binding",
        negative: true,
        invariant: "NoUnissuedEffect",
        fields: ["unsafeEffect = TRUE", "binding = 2", "progress = 1"],
        alternativeWitnesses: [
          ["unsafeEffect = TRUE", "binding = 2", "progress = 2"],
          ["unsafeEffect = TRUE", "binding = 2", "progress = 3"],
        ],
      },
      {
        name: "reserved-crash-reachable",
        negative: true,
        invariant: "NeverReservedCrashCompletion",
        fields: ['crashStage = "reserved"', "progress = 3", 'stage = "done"'],
      },
      {
        name: "promoted-crash-reachable",
        negative: true,
        invariant: "NeverPromotedCrashCompletion",
        fields: ['crashStage = "promoted"', "progress = 3", 'stage = "done"'],
      },
      {
        name: "release-crash-reachable",
        negative: true,
        invariant: "NeverReleaseCrashCompletion",
        fields: ['crashStage = "empty"', "progress = 3", 'stage = "done"'],
      },
      {
        name: "unknown-refusal-reachable",
        negative: true,
        invariant: "NeverUnknownRefusal",
        fields: ['stage = "unknown-retained"', "pending = 2", "savedNext = 0"],
      },
      {
        name: "fresh-release-retention-reachable",
        negative: true,
        invariant: "NeverFreshReleaseRetention",
        fields: [
          'stage = "release-failed"',
          "owner = 1",
          "directory = TRUE",
          "release = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-storage-call",
    module: "StorageCall",
    states: 45,
    invariant: "Safe",
    fields: [
      'failedAt = "Sent"',
      'phase = "Released"',
      "same = TRUE",
      "fence = FALSE",
    ],
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "seed-negative",
        negative: true,
        fields: [
          'failedAt = "Reply"',
          'op = "seed"',
          'phase = "Released"',
          "same = TRUE",
          "fence = FALSE",
        ],
        workers: 1,
      },
      {
        name: "stale-negative",
        negative: true,
        fields: [
          'failedAt = "Pending"',
          'phase = "Released"',
          "same = FALSE",
          "fence = FALSE",
        ],
        workers: 1,
      },
      {
        name: "leak-negative",
        negative: true,
        invariant: "NoFalseRetention",
        fields: [
          'failedAt = "Pending"',
          'phase = "Retained"',
          "same = TRUE",
          "fence = TRUE",
        ],
        workers: 1,
      },
      {
        name: "read-reachable",
        negative: true,
        invariant: "ReadRecoveryUnreachable",
        fields: [
          'failedAt = "Reply"',
          'op = "read"',
          'phase = "Recovery"',
          "same = TRUE",
          "fence = FALSE",
        ],
        workers: 1,
      },
      {
        name: "presend-reachable",
        negative: true,
        invariant: "UnstartedSeedUnreachable",
        fields: [
          'failedAt = "Pending"',
          'op = "seed"',
          'phase = "Recovery"',
          "same = TRUE",
          "fence = FALSE",
        ],
        workers: 1,
      },
    ],
  },
  {
    name: "native-storage-holder-read",
    module: "HolderRead",
    states: 217,
    invariant: "Safe",
    fields: ["attempt = 2", 'pc = "accepted"'],
    alternativeWitnesses: [["attempt = 3", 'pc = "accepted"']],
    additionalControls: [
      {
        name: "refusal-reachable",
        negative: true,
        invariant: "NeverRefused",
        fields: ["attempt = 3", 'pc = "refused"'],
        workers: 1,
      },
      {
        name: "repeat-accepted-reachable",
        negative: true,
        invariant: "NeverAcceptedAfterRetry",
        fields: ["attempt = 2", 'pc = "accepted"'],
        workers: 1,
      },
    ],
  },
  {
    // Which transport a planned routing or ownership read uses, the Docker CLI
    // or one request on the engine socket; see
    // docs/reference/native-compose-ownership.md.
    name: "native-engine-read-transport",
    module: "EngineReads",
    states: 1536,
    invariant: "SameEngine",
    fields: ["explicit = FALSE", "wrong = TRUE"],
    additionalControls: [
      {
        name: "one-table",
        negative: true,
        invariant: "Safe",
        fields: ["binding = 2", "stale = TRUE"],
        workers: 1,
      },
      {
        name: "fallback",
        negative: true,
        invariant: "NoFallback",
        fields: ["fellBack = TRUE"],
        workers: 1,
      },
      {
        name: "direct-context-reachable",
        negative: true,
        invariant: "NeverDirectContext",
        fields: ["explicit = FALSE", "directContext = TRUE", "wrong = FALSE"],
        workers: 1,
      },
      {
        name: "cli-kept-reachable",
        negative: true,
        invariant: "NeverKeepsCli",
        fields: ["keptCli = TRUE"],
        workers: 1,
      },
    ],
  },
  {
    name: "native-storage-witness",
    module: "Witness",
    states: 352,
    invariant: "NoSeedOnReopen",
    fields: [
      'operation = "resume"',
      "expected = 1",
      "enrolled = 1",
      "metadata = 1",
      "marker = 1",
      "seedWrites = 2",
      "enrollmentWrites = 1",
      "seedCapability = FALSE",
      "completionCapability = FALSE",
      "unsafeSeed = TRUE",
    ],
    additionalControls: [
      {
        name: "missing-witness",
        negative: true,
        invariant: "NoWorkloadWithoutWitness",
        fields: [
          'phase = "running"',
          "expected = 1",
          "enrolled = 1",
          "metadata = 1",
          "marker = 0",
          "unsafeStart = TRUE",
        ],
      },
      {
        name: "wrong-witness",
        negative: true,
        invariant: "NoWorkloadWithoutWitness",
        fields: [
          'phase = "running"',
          "expected = 1",
          "enrolled = 1",
          "metadata = 1",
          "marker = 2",
          "unsafeStart = TRUE",
        ],
      },
      {
        name: "foreign-metadata",
        negative: true,
        invariant: "NoWorkloadWithoutWitness",
        fields: [
          'phase = "running"',
          "expected = 1",
          "enrolled = 1",
          "metadata = 2",
          "marker = 1",
          "unsafeStart = TRUE",
        ],
      },
      {
        name: "premature-completion",
        negative: true,
        invariant: "NoUnprovedCompletion",
        fields: [
          'phase = "enrolled"',
          "expected = 1",
          "enrolled = 1",
          "metadata = 1",
          "marker = 0",
          "unsafeCompletion = TRUE",
        ],
      },
      {
        name: "expectation-replacement",
        negative: true,
        invariant: "NoChangedExpectation",
        fields: [
          'phase = "checking"',
          "expected = 2",
          "originalExpected = 1",
          "enrolled = 1",
          "unsafeReplacement = TRUE",
        ],
      },
      {
        name: "readonly-reenrollment",
        negative: true,
        invariant: "NoReadOnlyReenrollment",
        fields: [
          'phase = "checked"',
          "expected = 1",
          "enrolled = 1",
          "marker = 1",
          "enrollmentWrites = 2",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeReenrollment = TRUE",
        ],
      },
      {
        name: "recovery-seed",
        negative: true,
        invariant: "NoSeedOnReopen",
        fields: [
          'phase = "interrupted"',
          'operation = "recovery"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 0",
          "volumePresent = TRUE",
          "marker = 1",
          "seedWrites = 1",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeSeed = TRUE",
        ],
      },
      {
        name: "cold-reachable",
        negative: true,
        invariant: "NeverColdWorkload",
        fields: [
          'phase = "running"',
          'operation = "cold"',
          "expected = 1",
          "enrolled = 1",
          "marker = 1",
          "metadata = 1",
          "seedWrites = 1",
          "enrollmentWrites = 1",
          "unsafeStart = FALSE",
          "unsafeCompletion = FALSE",
        ],
      },
      {
        name: "resume-reachable",
        negative: true,
        invariant: "NeverReadOnlyResume",
        fields: [
          'phase = "running"',
          'operation = "resume"',
          "expected = 1",
          "enrolled = 1",
          "marker = 1",
          "metadata = 1",
          "resumes = 1",
          "seedWrites = 1",
          "enrollmentWrites = 1",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeSeed = FALSE",
          "unsafeStart = FALSE",
        ],
      },
      {
        name: "recovery-reachable",
        negative: true,
        invariant: "NeverEnrolledRecovery",
        fields: [
          'phase = "running"',
          'operation = "recovery"',
          "expected = 1",
          "enrolled = 1",
          "marker = 1",
          "metadata = 1",
          "crashes = 1",
          "seedWrites = 1",
          "enrollmentWrites = 1",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeSeed = FALSE",
          "unsafeStart = FALSE",
        ],
      },
      {
        name: "empty-intent-refusal-reachable",
        negative: true,
        invariant: "NeverEmptyIntentRefusal",
        fields: [
          'phase = "refused"',
          'operation = "recovery"',
          'disposition = "needs-explicit-reconcile"',
          "intent = TRUE",
          "expected = 0",
          "originalExpected = 0",
          "enrolled = 0",
          "volumePresent = FALSE",
          "marker = 0",
          "seedWrites = 0",
          "enrollmentWrites = 0",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
        ],
      },
      {
        name: "interrupted-missing-reachable",
        negative: true,
        invariant: "NeverInterruptedMissingRefusal",
        fields: [
          'phase = "refused"',
          'operation = "recovery"',
          'disposition = "needs-explicit-reconcile"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 0",
          "volumePresent = TRUE",
          "metadata = 1",
          "marker = 0",
          "seedWrites = 0",
          "enrollmentWrites = 0",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
        ],
      },
      {
        name: "interrupted-matching-reachable",
        negative: true,
        invariant: "NeverInterruptedMatchingRefusal",
        fields: [
          'phase = "refused"',
          'operation = "recovery"',
          'disposition = "needs-explicit-reconcile"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 0",
          "volumePresent = TRUE",
          "metadata = 1",
          "marker = 1",
          "seedWrites = 1",
          "enrollmentWrites = 0",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
        ],
      },
      {
        name: "missing-resume-refusal-reachable",
        negative: true,
        invariant: "NeverMissingResumeRefusal",
        fields: [
          'phase = "refused"',
          'operation = "resume"',
          'disposition = "witness-mismatch"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 1",
          "metadata = 1",
          "marker = 0",
          "seedWrites = 1",
          "enrollmentWrites = 1",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeStart = FALSE",
          "unsafeSeed = FALSE",
        ],
      },
      {
        name: "wrong-resume-refusal-reachable",
        negative: true,
        invariant: "NeverWrongResumeRefusal",
        fields: [
          'phase = "refused"',
          'operation = "resume"',
          'disposition = "witness-mismatch"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 1",
          "metadata = 1",
          "marker = 2",
          "seedWrites = 1",
          "enrollmentWrites = 1",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
          "unsafeStart = FALSE",
          "unsafeSeed = FALSE",
        ],
      },
      {
        name: "stale-proof-refusal-reachable",
        negative: true,
        invariant: "NeverStaleProofRefusal",
        fields: [
          'phase = "refused"',
          'operation = "cold"',
          'disposition = "needs-explicit-reconcile"',
          "expected = 1",
          "originalExpected = 1",
          "enrolled = 0",
          "metadata = 1",
          "marker = 0",
          "proof = TRUE",
          "unsafeCompletion = FALSE",
        ],
      },
      {
        name: "legacy-refusal-reachable",
        negative: true,
        invariant: "NeverLegacyRefusal",
        fields: [
          'phase = "refused"',
          'disposition = "needs-adoption"',
          "expected = 0",
          "originalExpected = 0",
          "enrolled = 0",
          "volumePresent = TRUE",
          "seedWrites = 0",
          "enrollmentWrites = 0",
          "seedCapability = FALSE",
          "completionCapability = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-file-material",
    module: "Material",
    states: 8388,
    invariant: "NoLostRecovery",
    fields: [
      'generation = "stopped"',
      "recoveryReference = FALSE",
      "members = {1, 2}",
      'retirement = "live"',
      'phase = "complete"',
    ],
    alternativeWitnesses: [
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {1, 2}",
        'retirement = "intent"',
        'phase = "complete"',
      ],
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {2}",
        'retirement = "live"',
        'phase = "complete"',
      ],
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {1}",
        'retirement = "live"',
        'phase = "complete"',
      ],
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {2}",
        'retirement = "intent"',
        'phase = "complete"',
      ],
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {1}",
        'retirement = "intent"',
        'phase = "complete"',
      ],
      [
        'generation = "stopped"',
        "recoveryReference = FALSE",
        "members = {}",
        'retirement = "live"',
        'phase = "complete"',
      ],
    ],
    additionalControls: [
      {
        name: "unproved-absence",
        negative: true,
        invariant: "NoUnprovedDeletion",
        fields: [
          'phase = "retiring"',
          'retirement = "intent"',
          "containerPresent = TRUE",
          "unsafeDelete = TRUE",
        ],
      },
      {
        name: "uncertain-hook",
        negative: true,
        invariant: "NoUnprovedDeletion",
        fields: [
          'phase = "retiring"',
          "hookPending = TRUE",
          "childPending = FALSE",
          "unsafeDelete = TRUE",
        ],
      },
      {
        name: "unknown-child",
        negative: true,
        invariant: "NoUnprovedDeletion",
        fields: [
          'phase = "retiring"',
          "hookPending = FALSE",
          "childPending = TRUE",
          "unsafeDelete = TRUE",
        ],
      },
      {
        name: "unknown-stop-child",
        negative: true,
        invariant: "NoUnprovedDeletion",
        fields: [
          'phase = "retiring"',
          'stopChild = "unknown"',
          "childPending = FALSE",
          "hookPending = FALSE",
          "unsafeDelete = TRUE",
        ],
      },
      {
        name: "stale-reference",
        negative: true,
        invariant: "NoUnprovedDeletion",
        fields: [
          'phase = "retiring"',
          "anchorVersion = 2",
          "ownerVersion = 1",
          "pendingVersion = 1",
          "unsafeDelete = TRUE",
        ],
      },
      {
        name: "stale-finalizer-owner",
        negative: true,
        invariant: "NoStaleCompletion",
        fields: [
          'phase = "complete"',
          'retirement = "retired"',
          "members = {}",
          "ownerVersion = 2",
          "pendingVersion = 1",
          "unsafeCommit = TRUE",
        ],
      },
      {
        name: "stale-finalizer-pending",
        negative: true,
        invariant: "NoStaleCompletion",
        fields: [
          'phase = "complete"',
          'retirement = "retired"',
          "members = {}",
          "ownerVersion = 1",
          "pendingVersion = 2",
          "unsafeCommit = TRUE",
        ],
      },
      {
        name: "missing-without-intent",
        negative: true,
        invariant: "NoInferredIntent",
        fields: [
          'phase = "retiring"',
          'retirement = "intent"',
          "missingWithoutIntent = TRUE",
          "unsafeIntent = TRUE",
        ],
      },
      {
        name: "partial-crash-reachable",
        negative: true,
        invariant: "NeverCompleteAfterPartialCrash",
        fields: [
          'generation = "stopped"',
          'retirement = "retired"',
          "members = {}",
          "partialCrash = TRUE",
          "crashes = 1",
          "unsafeCommit = FALSE",
        ],
      },
      {
        name: "missing-source-reachable",
        negative: true,
        invariant: "NeverCompleteWithoutSource",
        fields: [
          'generation = "stopped"',
          'retirement = "retired"',
          "members = {}",
          "sourceFresh = FALSE",
          "unsafeCommit = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-foreground-down-hooks",
    module: "DownHooks",
    states: 1288,
    invariant: "Safe",
    fields: [
      "unsafeBefore = TRUE",
      "beforeOpen = 2",
      'jState = "beforeStarted"',
      'jGen = "D"',
    ],
    alternativeWitnesses: [
      [
        "unsafeBefore = TRUE",
        "beforeOpen = 2",
        'jState = "beforeStarted"',
        'jGen = "F"',
      ],
    ],
    additionalControls: [
      {
        name: "unknown-generation",
        negative: true,
        fields: ["unsafeGen = TRUE", "newGen = TRUE", 'jState = "absent"'],
      },
      {
        name: "owed-after-interrupt",
        negative: true,
        fields: [
          "unsafeOwe = TRUE",
          "upInterrupted = TRUE",
          'jState = "owed"',
          'jGen = "F"',
        ],
      },
      {
        name: "complete-reachable",
        negative: true,
        invariant: "NeverComplete",
        fields: [
          'jState = "complete"',
          "afterDone = TRUE",
          "unsafeAfter = FALSE",
        ],
      },
      {
        name: "recovery-reachable",
        negative: true,
        invariant: "NeverRecovered",
        fields: [
          'fpc = "dead"',
          'jState = "complete"',
          'jGen = "D"',
          "unsafeBefore = FALSE",
          "unsafeAfter = FALSE",
        ],
      },
      {
        // HACK-2715, real VM at efcec5d3: without the boot-ended forfeit, a
        // down claims the ready run's owed record after the boot ended.
        name: "owed-after-boot-end",
        negative: true,
        fields: [
          "unsafeBoot = TRUE",
          "ended = TRUE",
          'jState = "beforeStarted"',
          'jGen = "D"',
        ],
      },
      {
        name: "after-owed-post-boot-reachable",
        negative: true,
        invariant: "NeverAfterPostBoot",
        fields: [
          "ended = TRUE",
          'jState = "complete"',
          'jGen = "D"',
          "unsafeBoot = FALSE",
          "unsafeAfter = FALSE",
        ],
      },
    ],
  },
  {
    name: "executable-digest-cache",
    module: "DigestCache",
    states: 1943,
    invariant: "CacheNeverStale",
    // Only CacheHit sets staleHit, and only from phase "idle", so these two
    // fields hold in every first violation, whichever tick the two-worker search
    // reaches first (it found the same stale hit at tick 1 and at tick 2).
    fields: ["staleHit = TRUE", 'phase = "idle"'],
  },
  {
    name: "native-status-start",
    module: "StatusStart",
    states: 110,
    invariant: "ReaderNeverFailsStart",
    fields: [
      "failedByReader = TRUE",
      "services = TRUE",
      "reader = TRUE",
      'lease = "reader"',
    ],
  },
  {
    name: "native-publisher-stop",
    module: "PublisherStop",
    states: 168,
    invariant: "NoUnsafeCleanup",
    fields: [
      'phase = "bridge-retired"',
      "publisher = TRUE",
      "unsafeCleanup = TRUE",
    ],
    alternativeWitnesses: [
      [
        'phase = "bridge-retired"',
        "publisher = FALSE",
        "bridge = FALSE",
        "unsafeCleanup = TRUE",
      ],
      ['phase = "stopped"', "publisher = FALSE", "unsafeCleanup = TRUE"],
    ],
    additionalControls: [
      {
        name: "uncommitted-exit",
        negative: true,
        invariant: "NoUncommittedExit",
        fields: [
          'phase = "bridge-retired"',
          "owner = TRUE",
          "exitProof = FALSE",
          "publisher = FALSE",
        ],
      },
      {
        name: "reservation-tail",
        negative: true,
        invariant: "NoStrandedReservation",
        fields: [
          'phase = "retired"',
          "reservation = TRUE",
          "publisher = FALSE",
        ],
      },
      {
        name: "frontend-loss",
        negative: true,
        invariant: "NoSilentOrphan",
        fields: ['phase = "ready"', "frontend = FALSE", "owner = TRUE"],
        alternativeWitnesses: [
          ['phase = "publisher-down"', "frontend = FALSE", "owner = TRUE"],
          [
            'phase = "publisher-exit-pending"',
            "frontend = FALSE",
            "owner = TRUE",
          ],
        ],
      },
      {
        name: "group-signal",
        negative: true,
        invariant: "NoInterruptRace",
        fields: [
          'phase = "enrolled"',
          "publisher = FALSE",
          "interruptedPublisher = TRUE",
          "bridge = TRUE",
        ],
      },
      {
        name: "completion-reachable",
        negative: true,
        invariant: "NeverComplete",
        fields: [
          'phase = "retired"',
          "bridge = FALSE",
          "publisher = FALSE",
          "unsafeCleanup = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-route-lookup",
    module: "RouteLookup",
    states: 498,
    invariant: "LiveRouteAllowed",
    fields: [
      'lookup = "deny"',
      'pending = "claimed"',
      'committed = [a |-> "original", b |-> "absent"]',
    ],
    alternativeWitnesses: [
      [
        'lookup = "deny"',
        'pending = "staged"',
        'committed = [a |-> "original", b |-> "claimed"]',
      ],
      [
        'lookup = "deny"',
        'pending = "absent"',
        'committed = [a |-> "original", b |-> "staged"]',
      ],
    ],
    additionalControls: [
      {
        name: "detached-inode",
        negative: true,
        invariant: "LiveRouteAllowed",
        fields: [
          'lookup = "deny"',
          "linked = FALSE",
          'committed = [a |-> "original", b |-> "claimed"]',
        ],
        alternativeWitnesses: ["absent", "staged"].map((phase) => [
          'lookup = "deny"',
          "linked = FALSE",
          `committed = [a |-> "original", b |-> "${phase}"]`,
        ]),
      },
      {
        name: "stale-claim",
        negative: true,
        invariant: "AllowMatchesOpenedClaim",
        fields: [
          'lookup = "allow"',
          'selected = "original"',
          'opened = [a |-> "absent", b |-> "absent"]',
        ],
        alternativeWitnesses: [
          ["absent", "claimed"],
          ["absent", "staged"],
          ["replacement", "absent"],
          ["replacement", "claimed"],
          ["replacement", "staged"],
        ].map(([claim, phase]) => [
          'lookup = "allow"',
          'selected = "original"',
          `opened = [a |-> "${claim}", b |-> "${phase}"]`,
        ]),
      },
      {
        name: "retirement-reachable",
        negative: true,
        invariant: "NeverDetachDuringRetirement",
        fields: [
          'lookup = "secondOpen"',
          "linked = FALSE",
          'pending = "none"',
          'selected = "original"',
          'opened = [a |-> "original", b |-> "staged"]',
          'committed = [a |-> "original", b |-> "absent"]',
        ],
      },
    ],
  },
  {
    name: "native-image-resolve",
    module: "ImageResolve",
    states: 125,
    invariant: "FormsBeforeEffects",
    // The first effect of a start whose form only the runtime refuses: the
    // VM start when the VM was stopped, else the first pull request.
    fields: ["vmStarts = 1", "asked = {}"],
    alternativeWitnesses: [["vmStarts = 0", "asked = {1}"]],
    additionalControls: [
      { name: "rebound", negative: false, states: 173 },
      {
        name: "unbound",
        negative: true,
        invariant: "RunsWhatWasReviewed",
        fields: ['phase = "started"', "asked = {1, 2}"],
      },
      {
        name: "keep-pulling",
        negative: true,
        invariant: "StopsAtFirstFailure",
        fields: ["asked = {1, 2}", "failed = TRUE"],
      },
      {
        name: "reachable",
        negative: true,
        invariant: "NeverStarted",
        fields: ['phase = "started"', "failed = FALSE"],
      },
    ],
  },
  {
    name: "native-owner-report",
    module: "OwnerReport",
    states: 32,
    invariant: "FailureIsReported",
    // The gate before HACK-3012: an owner whose start failed after the VM was
    // up exited without sending its error, and the launcher printed an
    // unconfirmed start.
    fields: [
      'owner = "exited"',
      'launcher = "unconfirmed"',
      'sent = "nothing"',
    ],
    additionalControls: [
      {
        name: "claims-kept",
        negative: true,
        invariant: "ClaimsOnlyWhatWasKept",
        fields: ["claims = TRUE", "kept = FALSE"],
      },
      {
        name: "no-drain",
        negative: true,
        invariant: "UnconfirmedMeansSilent",
        fields: ['launcher = "unconfirmed"', 'sent = "refusal"'],
      },
      {
        name: "reachable",
        negative: true,
        invariant: "NeverNamedCause",
        fields: ['launcher = "refusal"', 'shown = "outcome-and-cause"'],
      },
      {
        name: "silent",
        negative: true,
        invariant: "NeverUnconfirmed",
        fields: ['owner = "dead"', 'launcher = "unconfirmed"'],
      },
    ],
  },
  {
    name: "native-route-stop",
    module: "Stop",
    states: 202,
    invariant: "NoLostRecovery",
    fields: [
      'generation = "stopped"',
      'phase = "complete"',
      "claimHeld = TRUE",
      "workloadPresent = FALSE",
    ],
    additionalControls: [
      {
        name: "unproved-retirement",
        negative: true,
        invariant: "NoUnprovedRelease",
        fields: [
          'phase = "released"',
          "claimHeld = FALSE",
          "absenceObserved = FALSE",
          "unsafeRelease = TRUE",
        ],
      },
      {
        name: "stale-reference",
        negative: true,
        invariant: "NoUnprovedRelease",
        fields: [
          'phase = "released"',
          "claimHeld = FALSE",
          "absenceObserved = TRUE",
          "selected = 1",
          "version = 2",
          "unsafeRelease = TRUE",
        ],
      },
      {
        name: "uncertain-hook",
        negative: true,
        invariant: "NoUnprovedRelease",
        fields: [
          'phase = "released"',
          "claimHeld = FALSE",
          "absenceObserved = TRUE",
          "hookPending = TRUE",
          "unsafeRelease = TRUE",
        ],
      },
      {
        name: "completion-reachable",
        negative: true,
        invariant: "NeverComplete",
        fields: [
          'generation = "stopped"',
          'phase = "complete"',
          "claimHeld = FALSE",
          "workloadPresent = FALSE",
          "routePresent = FALSE",
          "hookPending = FALSE",
          "unsafeRelease = FALSE",
        ],
      },
    ],
  },
  {
    name: "registry-writer",
    module: "RegistryWriter",
    states: 7721,
    invariant: "NoLiveOwnershipLoss",
    fields: ["unsafeReap = TRUE", "lock = 0", "guard = 0"],
  },
  {
    name: "absent-publication-recovery",
    module: "Absent",
    states: 247,
    invariant: "NoPrematurePublication",
    fields: [
      "intent = TRUE",
      "complete = FALSE",
      "retired = FALSE",
      "published = TRUE",
      "unsafePublication = TRUE",
    ],
    alternativeWitnesses: [
      [
        "intent = TRUE",
        "complete = TRUE",
        "retired = FALSE",
        "published = TRUE",
        "unsafePublication = TRUE",
      ],
    ],
    additionalControls: [
      {
        name: "unwitnessed-cleanup",
        negative: true,
        invariant: "NoUnwitnessedCleanup",
        fields: [
          "intent = FALSE",
          "progress = 1",
          'engine = "recovery"',
          'foreground = "recovery"',
          "unsafeCleanup = TRUE",
        ],
      },
      {
        name: "stale-selection",
        negative: true,
        invariant: "NoUnwitnessedCleanup",
        fields: [
          "intent = TRUE",
          "selected = 1",
          "version = 2",
          "progress = 1",
          "unsafeCleanup = TRUE",
        ],
        alternativeWitnesses: [
          [
            "intent = TRUE",
            "selected = 1",
            "version = 2",
            "progress = 2",
            "unsafeCleanup = TRUE",
          ],
        ],
      },
      {
        name: "unconfirmed-retirement",
        negative: true,
        invariant: "NoUnconfirmedRetirement",
        fields: [
          "intent = FALSE",
          "complete = FALSE",
          "progress = 0",
          "retired = TRUE",
          "unsafeRetirement = TRUE",
        ],
        alternativeWitnesses: [
          [
            "intent = TRUE",
            "complete = FALSE",
            "progress = 0",
            "retired = TRUE",
            "unsafeRetirement = TRUE",
          ],
          [
            "intent = TRUE",
            "complete = FALSE",
            "progress = 1",
            "retired = TRUE",
            "unsafeRetirement = TRUE",
          ],
          [
            "intent = TRUE",
            "complete = FALSE",
            "progress = 2",
            "retired = TRUE",
            "unsafeRetirement = TRUE",
          ],
        ],
      },
    ],
  },
  {
    name: "missing-publication-lock",
    module: "MissingLock",
    states: 96,
    invariant: "NoPrematureConsumer",
    fields: [
      'stage = "owner"',
      'consumer = "ordinary"',
      "gate = FALSE",
      "unsafeAdmission = TRUE",
    ],
    additionalControls: [
      {
        name: "retired-admission",
        negative: true,
        invariant: "NoPrematureConsumer",
        fields: [
          'stage = "owner"',
          'consumer = "retired"',
          "gate = FALSE",
          "unsafeAdmission = TRUE",
        ],
      },
      {
        name: "stale-proof",
        negative: true,
        invariant: "NoUnprovedCompletion",
        fields: [
          'stage = "complete"',
          "selected = 1",
          "version = 2",
          "unsafeCompletion = TRUE",
        ],
      },
      {
        name: "replaced-lock",
        negative: true,
        invariant: "NoUnprovedCompletion",
        fields: [
          'stage = "complete"',
          'lockPath = "foreign"',
          "unsafeCompletion = TRUE",
        ],
      },
      {
        name: "old-holder",
        negative: true,
        invariant: "NoUncoordinatedLegacy",
        fields: [
          'stage = "intent"',
          'repair = "active"',
          "gate = TRUE",
          "legacyPublished = TRUE",
        ],
        alternativeWitnesses: laterIncompleteMissingLockStages.map((stage) => [
          `stage = "${stage}"`,
          'repair = "active"',
          "gate = TRUE",
          "legacyPublished = TRUE",
        ]),
      },
      {
        name: "completion-reachable",
        negative: true,
        invariant: "NeverComplete",
        fields: [
          'stage = "complete"',
          'lockPath = "replacement"',
          "unsafeCompletion = FALSE",
        ],
      },
    ],
  },
  {
    name: "shared-https-lifetime",
    module: "SharedHttps",
    states: 64,
    invariant: "NoPrematureShutdown",
    fields: ['mode = "closed"', "leases = {2}", "unsafeShutdown = TRUE"],
  },
  {
    // HACK-2813: two routed instances of one dead shared HTTPS owner. The
    // single-lease archive (`negative`, the code before) and an archive-only
    // release for the second instance (`no-member`) both leave a dead end;
    // the owner-wide publication check (`global-claims`) makes one instance
    // wait for the other.
    name: "shared-https-instances",
    module: "ArchiveInstances",
    states: 26,
    invariant: "NoDeadEnd",
    fields: [
      'owner = "dead"',
      'leases = {"main", "branch"}',
      'recovered = {"main", "branch"}',
      "released = {}",
    ],
    additionalControls: [
      {
        name: "no-member",
        negative: true,
        invariant: "NoDeadEnd",
        fields: [
          'owner = "archived"',
          'pinned = {"branch"}',
          'released = {"main"}',
        ],
        alternativeWitnesses: [
          ['owner = "archived"', 'pinned = {"main"}', 'released = {"branch"}'],
        ],
      },
      {
        // The guard before: every run of the pool owner had to have retired
        // its publications, so the first instance waited for the other one.
        name: "global-claims",
        negative: true,
        invariant: "EachProceeds",
        fields: [
          'owner = "dead"',
          'leases = {"main", "branch"}',
          'recovered = {"main"}',
          "released = {}",
        ],
        alternativeWitnesses: [
          [
            'owner = "dead"',
            'leases = {"main", "branch"}',
            'recovered = {"branch"}',
            "released = {}",
          ],
        ],
      },
      {
        name: "unproved-member",
        negative: true,
        invariant: "NoUnprovedRelease",
        fields: [
          'pinned = {"branch"}',
          'recovered = {"main"}',
          'released = {"main", "branch"}',
        ],
        alternativeWitnesses: [
          [
            'pinned = {"main"}',
            'recovered = {"branch"}',
            'released = {"main", "branch"}',
          ],
        ],
      },
    ],
  },
  {
    name: "previous-boot-shared-https",
    module: "ArchiveHttps",
    states: 92,
    invariant: "NoPrematurePublication",
    fields: [
      "intent = TRUE",
      "complete = FALSE",
      'archived = {"owner"}',
      "crashed = TRUE",
      "published = TRUE",
      "unsafePublication = TRUE",
    ],
    alternativeWitnesses: [
      [
        "intent = TRUE",
        "complete = FALSE",
        'archived = {"owner", "socket"}',
        "crashed = TRUE",
        "published = TRUE",
        "unsafePublication = TRUE",
      ],
    ],
    additionalControls: [
      {
        name: "stale-selection",
        negative: true,
        invariant: "NoUnprovedArchive",
        fields: [
          "intent = TRUE",
          "selected = 1",
          "version = 2",
          "engine = TRUE",
          'admission = "recovery"',
          'archived = {"owner"}',
          "unsafeArchive = TRUE",
        ],
        alternativeWitnesses: [
          [
            "intent = TRUE",
            "selected = 1",
            "version = 2",
            "engine = TRUE",
            'admission = "recovery"',
            'archived = {"owner", "socket"}',
            "unsafeArchive = TRUE",
          ],
          [
            "intent = TRUE",
            "selected = 1",
            "version = 2",
            "engine = TRUE",
            'admission = "recovery"',
            'archived = {"socket"}',
            "unsafeArchive = TRUE",
          ],
        ],
      },
      {
        name: "unproved-archive",
        negative: true,
        invariant: "NoUnprovedArchive",
        fields: [
          "intent = TRUE",
          "eligible = FALSE",
          "engine = TRUE",
          'admission = "recovery"',
          'archived = {"owner"}',
          "unsafeArchive = TRUE",
        ],
        alternativeWitnesses: [
          [
            "intent = TRUE",
            "eligible = FALSE",
            "engine = TRUE",
            'admission = "recovery"',
            'archived = {"owner", "socket"}',
            "unsafeArchive = TRUE",
          ],
          [
            "intent = TRUE",
            "eligible = FALSE",
            "engine = TRUE",
            'admission = "recovery"',
            'archived = {"socket"}',
            "unsafeArchive = TRUE",
          ],
        ],
      },
    ],
  },
  {
    name: "native-failed-start-retry",
    module: "FailedStartRetry",
    states: 115,
    negativeWorkers: 1,
    invariant: "FreshSelection",
    fields: [
      'step = "selected"',
      'owner = "retired"',
      "mapped = FALSE",
      "reads = 1",
    ],
    additionalControls: [
      {
        name: "stale",
        negative: true,
        invariant: "NoStaleRefusal",
        fields: [
          'step = "refused"',
          "reads = 0",
          "mapped = TRUE",
          "canceled = FALSE",
        ],
      },
      {
        name: "selected",
        negative: true,
        invariant: "NeverSelectedOnRetry",
        fields: [
          'step = "selected"',
          'owner = "retired"',
          "mapped = TRUE",
          "reads = 2",
          "canceled = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-startup-owner",
    module: "Owner",
    states: 1720,
    invariant: "NoUnownedResources",
    fields: [
      'mapping = "none"',
      'phase = "exited"',
      'receipt = "authenticated"',
      'resources = "present"',
    ],
    additionalControls: [
      // --wait: the mapping is still saved at started; the release is at ready.
      { name: "wait", negative: false, states: 806 },
      {
        // The launcher is released at started before stop.owe committed.
        name: "detached-before-bookkeeping",
        negative: true,
        invariant: "NoPrematureReturn",
        fields: [
          'launcher = "returned"',
          "accepted = TRUE",
          "startedSeen = TRUE",
          'mapping = "published"',
          "bookkept = FALSE",
        ],
      },
      {
        // No release gate at all: success before every container started.
        name: "detached-before-started",
        negative: true,
        invariant: "NoPrematureReturn",
        fields: [
          'launcher = "returned"',
          "accepted = TRUE",
          "startedSeen = FALSE",
        ],
      },
      {
        // The same gap under --wait: success before ready.
        name: "detached-before-ready-wait",
        negative: true,
        invariant: "NoPrematureReturn",
        fields: ['launcher = "returned"', "accepted = TRUE", "readied = FALSE"],
      },
      {
        // Finding B: the launcher is released before the run mapping is saved.
        name: "mapping-after-line",
        negative: true,
        invariant: "NoReturnWithoutMapping",
        fields: [
          'launcher = "notified"',
          'mapping = "none"',
          "startedSeen = TRUE",
          "bookkept = TRUE",
        ],
      },
      {
        // Finding B under --wait: released at ready with no mapping saved.
        name: "mapping-after-line-wait",
        negative: true,
        invariant: "NoReturnWithoutMapping",
        fields: ['launcher = "notified"', 'mapping = "none"', "readied = TRUE"],
      },
      {
        // The owner accepts a stop half-way through a publication, so the stop
        // misses its staged route.
        name: "stop-mid-publication",
        negative: true,
        invariant: "NoHalfPublicationAfterStop",
        fields: [
          'phase = "stopped"',
          'pub = "publishing"',
          'route = "bound"',
          "recorded = FALSE",
        ],
      },
      {
        // The owner accepts a stop between started and ready without
        // cancelling its wait.
        name: "down-leaves-owner-waiting",
        negative: true,
        invariant: "DownCancelsWait",
        fields: [
          'phase = "started"',
          'down = "accepted"',
          'acceptAt = "started"',
          'wait = "waiting"',
        ],
      },
      {
        // A queued stop takes effect without the owner's acceptance.
        name: "stop-without-accept",
        negative: true,
        invariant: "StoppedOwnerNotWaiting",
        fields: [
          'phase = "stopped"',
          'down = "done"',
          'acceptAt = "none"',
          'wait = "waiting"',
        ],
      },
      {
        // The owner stops the run before the frontend's own controller is
        // aborted: the frontend still waits on a stopped owner.
        name: "stop-before-frontend-cancel",
        negative: true,
        invariant: "StoppedFrontendCancelled",
        fields: [
          'phase = "stopped"',
          'down = "done"',
          'acceptAt = "started"',
          'wait = "cancelled"',
          'frontend = "live"',
        ],
      },
      {
        name: "refused-inspection",
        negative: true,
        invariant: "NoUnrecordedRefusal",
        fields: [
          'mapping = "none"',
          'phase = "exited"',
          'receipt = "refused"',
          'resources = "present"',
        ],
      },
    ],
  },
  {
    // HACK-1953. The negative control runs the stop request in the terminal's
    // process group: one Ctrl-C leaves a pending restart.
    name: "native-restart-intent",
    module: "RestartIntent",
    states: 40,
    invariant: "InterruptLeavesNoIntent",
    fields: [
      "crashed = FALSE",
      "interrupted = TRUE",
      'intent = "prepared"',
      'restart = "failed"',
    ],
    additionalControls: [
      {
        // A crashed restart frontend after (or before) the old owner stopped
        // itself, when a prepared intent requires an active graph.
        name: "no-resume",
        negative: true,
        invariant: "NoRecoveryLoop",
        fields: [
          "crashed = TRUE",
          'graph = "stopped"',
          'intent = "prepared"',
          'restart = "failed"',
        ],
      },
      {
        // The v5.0.0-next.12 behavior: neither mechanism, so up and restart
        // refuse each other.
        name: "shared-group-loop",
        negative: true,
        invariant: "NoRecoveryLoop",
        fields: [
          'graph = "stopped"',
          'intent = "prepared"',
          'owner = "retired"',
          'restart = "failed"',
        ],
      },
    ],
  },
  {
    // A selected graph with no possible overlap must use the primary session.
    name: "direct-chain",
    module: "DirectChain",
    states: 9805,
    invariant: "ExactChoice",
    negativeWorkers: 1,
    fields: ['mode = "peers"', "selected = {1, 2}", "edges = {<<1, 2>>}"],
    additionalControls: [
      {
        name: "forward",
        negative: true,
        workers: 1,
        invariant: "StopOrder",
        fields: ["restart = TRUE", "selected = {1, 2}", "stopped = {1}"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "AllStoppedFirst",
        fields: ["stopFailed = TRUE", "started = {1}", "stopped = {}"],
      },
      {
        name: "early",
        negative: true,
        workers: 1,
        invariant: "ParentsReady",
        fields: ["started = {1, 2}", "ready = {}", "edges = {<<1, 2>>}"],
      },
      {
        name: "unfiltered",
        negative: true,
        workers: 1,
        invariant: "ExactChoice",
        fields: [
          "restart = TRUE",
          'mode = "primary"',
          "selected = {1, 3}",
          "edges = {<<1, 2>>, <<2, 3>>, <<3, 4>>}",
        ],
      },
    ],
  },
  {
    // A waiting monitor must never pin a sibling's startup pipe.
    name: "monitor-pipes",
    module: "MonitorPipes",
    states: 213,
    invariant: "AvailableWhileLive",
    negativeWorkers: 1,
    fields: ['child = "live"', 'monitor = "waiting"', 'writers = {"monitor"}'],
    additionalControls: [
      {
        name: "report",
        negative: true,
        workers: 1,
        invariant: "ReportFirst",
        fields: ['monitor = "waiting"', "needsPid = TRUE", "reported = FALSE"],
      },
      {
        name: "early",
        negative: true,
        workers: 1,
        invariant: "OnlyEOF",
        fields: ["eof = TRUE", 'child = "setup"', 'writers = {"child"}'],
      },
      {
        name: "status",
        negative: true,
        workers: 1,
        invariant: "PreserveStatus",
        fields: [
          'monitor = "reaped"',
          'status = "failure"',
          'result = "success"',
        ],
        alternativeWitnesses: [
          ['monitor = "reaped"', 'status = "signal"', 'result = "success"'],
        ],
      },
    ],
  },
  {
    // A successful session belongs to one start or restart, across both phases.
    name: "direct-peers",
    module: "DirectPeers",
    states: 91,
    invariant: "Matching",
    negativeWorkers: 1,
    fields: [
      'pool = "active"',
      'identity = "otherBoot"',
      'phase = "start"',
      'ack = {"stop"}',
    ],
    alternativeWitnesses: [
      [
        'pool = "active"',
        'identity = "otherAgent"',
        'phase = "start"',
        'ack = {"stop"}',
      ],
    ],
    additionalControls: [
      {
        name: "old",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['pool = "checking"', 'age = "expired"', 'phase = "start"'],
      },
      {
        name: "dirty",
        negative: true,
        workers: 1,
        invariant: "Quiet",
        fields: ['pool = "checking"', "clean = FALSE", 'phase = "start"'],
      },
      {
        name: "share",
        negative: true,
        workers: 1,
        invariant: "Exclusive",
        fields: ['pool = "checking"', "held = {1, 2}"],
      },
      {
        name: "lost",
        negative: true,
        workers: 1,
        invariant: "CompletedOnly",
        fields: [
          'pool = "idle"',
          "failed = TRUE",
          'issued = {"stop"}',
          "ack = {}",
        ],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: [
          'pool = "checking"',
          "failed = TRUE",
          'issued = {"stop"}',
          "ack = {}",
        ],
      },
      {
        name: "leak",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['pool = "idle"', 'phase = "done"'],
      },
    ],
  },
  {
    // HACK-3478, experimental in-place restart. The negative control lets the
    // owner report a failure after effects as the pre-effect refusal, so the
    // CLI falls back over a changed graph.
    name: "native-restart-in-place",
    module: "RestartInPlace",
    states: 214,
    invariant: "FallbackOnlyWithoutEffects",
    negativeWorkers: 1,
    fields: [
      'cli = "fallback"',
      "effects = TRUE",
      'reply = "refused"',
      'containers = "stopped"',
    ],
    additionalControls: [
      {
        // Stopping before the `extending` journal is durable leaves a window
        // where services are down with nothing recorded for down or status.
        name: "stop-before-journal",
        negative: true,
        workers: 1,
        invariant: "StoppedWindowJournaled",
        fields: [
          'owner = "resuming"',
          'containers = "stopped"',
          'journal = "clear"',
        ],
      },
      {
        // The exit monitor without the settled observation: it ends the run
        // on the restart's own stopped window (review finding, round 1).
        name: "unsettled-monitor",
        negative: true,
        workers: 1,
        invariant: "NoVerdictMidRequest",
        fields: [
          'verdict = "midrequest"',
          'journal = "extending"',
          'containers = "stopped"',
        ],
      },
      {
        // A fallback that starts its replacement before the old owner retired.
        name: "early-replacement",
        negative: true,
        workers: 1,
        invariant: "SingleOwner",
        fields: ["owners = 2", "fullStarted = TRUE", 'cli = "fallback"'],
      },
      {
        // Naming `hack up` at once after a settled rollback, while the
        // original frontend may still be stopping the run (review round 4).
        name: "settle-late",
        negative: true,
        workers: 1,
        invariant: "AdvertiseAfterStop",
        fields: ['cli = "failed"', 'reply = "rolledback"', 'owner = "serving"'],
      },
    ],
  },
  {
    name: "native-start-lock-wait",
    module: "LeaseWait",
    states: 31,
    invariant: "NoEffectWhileHeld",
    fields: ['holder = "second"', 'waiter = "acquired"', "earlyEffect = TRUE"],
    additionalControls: [
      {
        name: "acquisition-reachable",
        negative: true,
        invariant: "NeverAcquired",
        fields: [
          'holder = "second"',
          'waiter = "acquired"',
          "earlyEffect = FALSE",
        ],
      },
      {
        name: "expiry-reachable",
        negative: true,
        invariant: "NeverExpired",
        fields: ['waiter = "expired"', "elapsed = 5", "earlyEffect = FALSE"],
      },
      {
        // HACK-2724: a start's 35 s wait outlasts another project's stop,
        // which holds the lease for about 31 s (one tick is one second).
        name: "stop-outlasted",
        negative: false,
        states: 160,
      },
      {
        // The old 5 s start wait refused while that stop still held the lease.
        name: "old-start-bound",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: ['waiter = "expired"', "elapsed = 5"],
      },
      {
        // The wait stays bounded: a holder past it is refused, still named.
        name: "stop-past-bound",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: ['waiter = "expired"', "elapsed = 35"],
      },
      {
        // Review finding: a boot that waited while a peer booted the pool
        // refused its rechecks under the lease (admission_owner_changed).
        name: "peer-boot-refused",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: ['waiter = "refused"', 'pool = "running"'],
      },
      {
        // The fix is reachable: that boot resumes the running pool instead.
        name: "peer-boot-resumed",
        negative: true,
        invariant: "NeverResumed",
        fields: ['waiter = "resumed"', 'pool = "running"', 'holder = "second"'],
      },
      {
        // HACK-2732: two retained starts on one stopped pool. The guard reads
        // eligibility under the startup lease; a selection stale only by the
        // peer's boot is selected again once, and the start joins the pool.
        name: "retained-guard",
        module: "RetainedGuard",
        negative: false,
        states: 22,
      },
      {
        // The old order: the guard before the lease sees the peer's boot in
        // progress (`booting`) and refuses graph_retained_startup.
        name: "retained-guard-before-lease",
        module: "RetainedGuard",
        negative: true,
        invariant: "NoRefusal",
        ...retainedGuardEither("booting", "refused", ['pool = "booting"']),
      },
      {
        // Under the lease but without the changed-pool retry, the start that
        // waited out the peer's boot refuses its stale selection.
        name: "retained-guard-no-join",
        module: "RetainedGuard",
        negative: true,
        invariant: "NoRefusal",
        ...retainedGuardEither("booted", "refused", ['pool = "running"']),
      },
      {
        // A replaced owner (new token, machine and disks) never starts, even
        // with the retry.
        name: "retained-guard-replaced",
        module: "RetainedGuard",
        negative: false,
        states: 38,
      },
      {
        // ... and it is refused, not waited out or joined.
        name: "retained-guard-replaced-refuses",
        module: "RetainedGuard",
        negative: true,
        invariant: "NoRefusal",
        fields: ["token = 1"],
      },
      {
        // Three projects' retained starts: one boots, two select again and join.
        name: "retained-guard-three",
        module: "RetainedGuard",
        negative: false,
        states: 167,
      },
      {
        // Other projects change the pool (their own share, network, capacity)
        // twice: a start refuses only for a replaced owner or after its one
        // retry met another change (`RefusedOnlyAfterRetry`).
        name: "retained-guard-peer-changes",
        module: "RetainedGuard",
        negative: false,
        states: 761,
      },
      {
        // ... and that second change is reachable: it is reported as it comes,
        // naming the retry, not retried without bound.
        name: "retained-guard-changed-twice",
        module: "RetainedGuard",
        negative: true,
        invariant: "NoRefusal",
        ...retainedGuardEither("preflight", "refused", ["peer = 2"], true),
      },
      {
        // The retry then the join is reachable.
        name: "retained-guard-rejoins",
        module: "RetainedGuard",
        negative: true,
        invariant: "NeverJoinedAfterRetry",
        ...retainedGuardEither("booted", "joined", [], true),
      },
    ],
  },
  {
    // HACK-2669: a service command (exec, and the dependency refresh before
    // exec and run) waits out the ready owner's brief lease holds instead of
    // refusing provider_busy. The negative control is the old nonblocking
    // acquisition.
    name: "native-command-lease",
    module: "CommandLease",
    states: 74,
    invariant: "BriefHolderNeverRefuses",
    fields: ['cmd = "refused"', 'lease = "owner"', "elapsed = 0"],
    additionalControls: [
      {
        // Review finding: a waiter on an owner's loop thread that passed no
        // check held a pending signal across the wait.
        name: "unchecked-signal",
        negative: true,
        invariant: "SignalNotHeld",
        fields: [
          'cmd = "waiting"',
          "signal = TRUE",
          "sigAt = 0",
          "elapsed = 1",
        ],
        // With two workers TLC may report a longer violation first (the signal
        // at elapsed 1, held to elapsed 2; hosted CI, PR #1563). One worker
        // reports this control's own shortest trace.
        workers: 1,
      },
      {
        // Without the check, a signal that arrived during the wait could
        // still be followed by admission.
        name: "unchecked-admission",
        negative: true,
        invariant: "NoAdmissionAfterSignal",
        fields: ['cmd = "admitted"', "signal = TRUE", 'lease = "command"'],
      },
      {
        // The wait stays bounded: a holder that keeps the lease past it is
        // still refused, with the holder named.
        name: "long-holder",
        negative: true,
        fields: ['cmd = "refused"', 'lease = "owner"', "elapsed = 4"],
      },
      {
        name: "admitted-after-wait",
        negative: true,
        invariant: "NeverAdmittedAfterWait",
        fields: ['cmd = "admitted"', 'lease = "command"', "elapsed = 1"],
      },
      {
        // HACK-2729: `hack exec` in one project while another project's
        // `hack down` holds the lease for about 31 s (one tick is one second),
        // and a second holder may take it between the refresh and the exec.
        // The requesting side waits 35 s for each step, sends only under its
        // own lease, and says "unconfirmed" only after it sent the command.
        name: "exec-outlasts-stop",
        module: "ExecStopWait",
        negative: false,
        states: 352,
      },
      {
        // The reported failure: the 15 s wait expired during the stop and
        // was reported as unconfirmed although nothing had been sent.
        name: "old-exec-bound",
        module: "ExecStopWait",
        negative: true,
        invariant: "UnconfirmedOnlyAfterSend",
        fields: [
          'phase = "refused"',
          'report = "unconfirmed"',
          "sent = FALSE",
          "elapsed = 15",
        ],
      },
      {
        // An honest refusal alone is not the fix: at 15 s the exec still
        // refuses while the stop runs.
        name: "honest-old-bound",
        module: "ExecStopWait",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: ['phase = "refused"', 'report = "not-run"', "elapsed = 15"],
      },
      {
        // The wait stays bounded: a holder past 35 s is refused, nothing sent.
        name: "exec-past-bound",
        module: "ExecStopWait",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: [
          'phase = "refused"',
          'report = "not-run"',
          "sent = FALSE",
          "elapsed = 35",
        ],
      },
      {
        // ... and that refusal still says the command did not run.
        name: "exec-past-bound-honest",
        module: "ExecStopWait",
        negative: false,
        states: 393,
      },
      {
        // The exec runs after the stop held the lease for all 31 s.
        name: "exec-ran-after-stop",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverRanAfterStop",
        fields: ['report = "ran"', "sent = TRUE", "held = 31"],
      },
      {
        // The exec waits out a second holder that took the lease after the
        // refresh, then runs.
        name: "exec-ran-after-peer",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverRanAfterPeer",
        fields: ['report = "ran"', "sent = TRUE", "holds = 2"],
      },
      {
        // A reply lost after the send is still reported as unconfirmed.
        name: "exec-unconfirmed-after-send",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverUnconfirmed",
        fields: ['report = "unconfirmed"', "sent = TRUE", 'phase = "done"'],
      },
      {
        // Negative control: an exec that sends without its own lease breaks
        // NoSendWhileHeld, so that invariant is not vacuous.
        name: "send-while-held",
        module: "ExecStopWait",
        negative: true,
        invariant: "NoSendWhileHeld",
        fields: ["sentHeld = TRUE", "sent = TRUE", 'phase = "sent"'],
      },
      {
        // HACK-2739: authored `hack exec` during another project's 31 s stop.
        // The requesting process waits 35 s for a free lease and sends nothing;
        // the owner's own wait keeps 15 s (SecondBound) on its only loop. The
        // exec outlasts the stop and is never refused.
        name: "authored-outlasts-stop",
        module: "ExecStopWait",
        negative: false,
        states: 192,
      },
      {
        // A second holder may take the lease between the requester's wait and
        // the owner's, and a stop may outlast the requester's bound: every
        // refusal is still reported as not run, and "unconfirmed" only follows
        // a send.
        name: "authored-peer-race",
        module: "ExecStopWait",
        negative: false,
        states: 293,
      },
      {
        // That race is reachable: the owner's 15 s wait refuses as not run,
        // nothing sent (the owner's pre-effect code).
        name: "authored-peer-refused",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverRefusedAtSecondWait",
        fields: [
          'phase = "refused"',
          'report = "not-run"',
          "sent = FALSE",
          "elapsed = 15",
          "holds = 2",
        ],
      },
      {
        // The failure confirmed on a real VM: no requester wait, the owner's
        // 15 s wait expired during the stop, and it was reported as
        // unconfirmed although nothing ran.
        name: "authored-old",
        module: "ExecStopWait",
        negative: true,
        invariant: "UnconfirmedOnlyAfterSend",
        fields: [
          'phase = "refused"',
          'report = "unconfirmed"',
          "sent = FALSE",
          "elapsed = 15",
        ],
      },
      {
        // An honest refusal alone is not the fix: without the requester's
        // wait the exec still refuses at 15 s while the stop runs.
        name: "authored-honest-no-wait",
        module: "ExecStopWait",
        negative: true,
        invariant: "StopNeverRefuses",
        fields: ['phase = "refused"', 'report = "not-run"', "elapsed = 15"],
      },
      {
        // The authored exec runs after the stop held the lease for all 31 s.
        name: "authored-ran-after-stop",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverRanAfterStop",
        fields: ['report = "ran"', "sent = TRUE", "held = 31"],
      },
      {
        // HACK-2742: the owner's check (a pending signal, its own
        // `hack down`) may end its wait. That refusal sent nothing and is
        // reported as not run; "unconfirmed" still only follows a send. The
        // same shape covers authored `hack run` and interactive `hack exec`.
        name: "authored-cancel",
        module: "ExecStopWait",
        negative: false,
        states: 335,
      },
      {
        // The report before the fix: the owner's plain refusal read as
        // "unconfirmed" although nothing was sent.
        name: "authored-cancel-old",
        module: "ExecStopWait",
        negative: true,
        invariant: "UnconfirmedOnlyAfterSend",
        fields: [
          "cancelled = TRUE",
          'phase = "refused"',
          'report = "unconfirmed"',
          "sent = FALSE",
        ],
      },
      {
        // The owner's check ending its wait is reachable, as not run.
        name: "authored-cancel-reach",
        module: "ExecStopWait",
        negative: true,
        invariant: "NeverCancelled",
        fields: ["cancelled = TRUE", 'report = "not-run"', "sent = FALSE"],
      },
      {
        // HACK-2742 review (Codex P1): the owner accepts each authored command
        // with one byte before any effect. "not started" only without that
        // byte, the command never began, and after it every failure is
        // "unconfirmed".
        name: "accept-positive",
        module: "CommandAccept",
        negative: false,
        states: 68,
      },
      {
        // The rule before the fix, "closed with no byte of answer, then the
        // owner's own cleanup": a command whose reply was lost after it ran,
        // followed by the owner's `hack down`, is reported as not started.
        name: "accept-old-retirement",
        module: "CommandAccept",
        negative: true,
        invariant: "NothingRanWhenNotStarted",
        fields: [
          'report = "not-started"',
          "started = TRUE",
          'owner = "cleanup"',
        ],
      },
      {
        // Without the interactive leash check, this side's own shutdown hides
        // a queued accept byte and reads as the owner's close.
        name: "accept-no-leash-check",
        module: "CommandAccept",
        negative: true,
        invariant: "NotStartedOnlyWithoutAccept",
        fields: ['report = "not-started"', "accepted = TRUE", "local = TRUE"],
      },
      {
        // VM row 4 stays reachable: a backlog request the owner never took,
        // then its cleanup, is reported as not started.
        name: "accept-backlog-reach",
        module: "CommandAccept",
        negative: true,
        invariant: "NeverBacklogNotStarted",
        fields: ['report = "not-started"', "took = FALSE", 'owner = "cleanup"'],
      },
      {
        // Codex's case is reachable and reported as unconfirmed.
        name: "accept-lost-reply-reach",
        module: "CommandAccept",
        negative: true,
        invariant: "NeverLostReplyUnconfirmed",
        fields: [
          'report = "unconfirmed"',
          "started = TRUE",
          "replied = FALSE",
          'owner = "cleanup"',
        ],
      },
    ],
  },
  {
    // HACK-2669 rows 1, 3, 4, HACK-2707, HACK-2708, HACK-2709: the warm-up
    // window after `up -d`. The shared HTTPS owner's startup, acquire and
    // release contend for the provider lease with commands and a stop. The
    // negative control is the old single nonblocking graph read at the ready
    // line: a brief holder made the acquire refuse and the run was torn down.
    name: "native-warmup-window",
    module: "WarmupWindow",
    states: 272,
    invariant: "NoTeardownByBriefHolder",
    fields: ["torn = TRUE", 'https = "refused"', 'lease = "cmd"'],
    additionalControls: [
      {
        // HACK-2708: the release after Ctrl-C read once while an exec that
        // waited for the lease held it.
        name: "nonblocking-release",
        negative: true,
        invariant: "NoRecoveryRequired",
        fields: ['fin = "unconfirmed"', 'https = "retained"', 'lease = "cmd"'],
      },
      {
        // HACK-2707: the authority gave up on the lease a `hack down` held
        // for its stop, leaving the shared owner's startup failure retained.
        name: "short-authority-wait",
        negative: true,
        invariant: "NoRecoveryRequired",
        fields: ['fin = "unconfirmed"', 'https = "startupFailed"'],
      },
      {
        // #1260 review, M3: a stop that holds the lease longer than the
        // authority's wait (StopHold > AuthorityWait) still ends confirmed:
        // recovery retires the owner generation that admitted nothing.
        name: "long-stop",
        negative: false,
        states: 510,
      },
      {
        // #1260 review, M3: the same long stop with the startup failure
        // retained (the head before this fix) needs recovery.
        name: "long-stop-retained",
        negative: true,
        invariant: "NoRecoveryRequired",
        fields: [
          'run = "stopped"',
          "torn = FALSE",
          'fin = "unconfirmed"',
          'https = "startupFailed"',
        ],
      },
      {
        // HACK-2707: cleanup did not wait for the in-flight acquisition.
        name: "cleanup-before-settled",
        negative: true,
        invariant: "NoRecoveryRequired",
        fields: ['fin = "unconfirmed"', 'https = "authority"'],
        alternativeWitnesses: [['fin = "unconfirmed"', 'https = "verify"']],
      },
      {
        // The same omission could acknowledge a lifetime whose acquisition
        // had not even started its intent.
        name: "acquire-after-cleanup",
        negative: true,
        invariant: "NoAcquisitionAfterCleanup",
        fields: ['fin = "confirmed"', 'https = "pending"'],
        alternativeWitnesses: [
          ['fin = "confirmed"', 'https = "authority"'],
          ['fin = "confirmed"', 'https = "verify"'],
        ],
        // With two workers a loaded runner may report a longer violation first:
        // a cleanup that starts once the acquisition moved on leaves
        // `fin = "unconfirmed"`, the bug cleanup-before-settled isolates (hosted
        // CI, PR #1273). One worker reports this control's own shortest trace.
        workers: 1,
      },
      {
        // The waits stay bounded: a holder that outlasts the read's wait
        // still makes the acquire refuse.
        name: "long-holder",
        negative: true,
        invariant: "NoTeardownByBriefHolder",
        fields: ["torn = TRUE", 'https = "refused"', 'lease = "cmd"'],
      },
      {
        // Reachability: a stop during warm-up ends with a refused acquire,
        // a verified release and confirmed cleanup.
        name: "released-after-refusal",
        negative: true,
        invariant: "NeverReleasedAfterRefusal",
        fields: [
          'fin = "confirmed"',
          'https = "released"',
          "refusedSeen = TRUE",
        ],
      },
      {
        // HACK-2720: the shared owner killed while its run is ready. The
        // authority notices its closed owner pipe within the deadline and stops
        // its Caddy; `down` retires the exited owner and the next `up` starts.
        name: "serving-exit",
        module: "ServingExit",
        negative: false,
        states: 9,
      },
      {
        // The old serving loop: `poll` never reports the closed named FIFO on
        // macOS and waited with no timeout, so the authority served forever.
        name: "serving-exit-old",
        module: "ServingExit",
        negative: true,
        invariant: "NoticedInTime",
        fields: ['authority = "serving"', 'owner = "killed"', "since = 3"],
      },
      {
        // An authority that exits without stopping its Caddy leaves the port
        // held, so `down` cannot prove the children gone.
        name: "serving-exit-caddy-left",
        module: "ServingExit",
        negative: true,
        invariant: "DownConfirms",
        fields: ['caddy = "running"', 'down = "refused"'],
      },
      {
        // Recovery that can release a lease only through a live owner: `down`
        // fails and the next `up` refuses E_RECOVERY_REQUIRED.
        name: "serving-exit-retained",
        module: "ServingExit",
        negative: true,
        invariant: "NoRecoveryRequired",
        fields: [
          'up = "recoveryRequired"',
          'records = "held"',
          'down = "refused"',
        ],
      },
      {
        // A pipe check that reports end of file while the owner still holds
        // its writer stops a healthy owner's children: NoFalseExit can fail.
        name: "serving-exit-spurious-eof",
        module: "ServingExit",
        negative: true,
        invariant: "NoFalseExit",
        fields: ['owner = "ready"', 'authority = "exited"'],
      },
      {
        // Recovery without its owner-process proof retires a live owner's
        // records: NoLiveRetire can fail.
        name: "serving-exit-unproven",
        module: "ServingExit",
        negative: true,
        invariant: "NoLiveRetire",
        fields: ['owner = "ready"', 'records = "retired"'],
      },
      {
        // Reachability: a killed owner is recovered and the next `up` starts.
        name: "serving-exit-recovered",
        module: "ServingExit",
        negative: true,
        invariant: "NeverStartedAfterKill",
        fields: [
          'up = "started"',
          'records = "retired"',
          'caddy = "stopped"',
          'authority = "exited"',
        ],
      },
    ],
  },
  {
    name: "stopped-pool-startup",
    module: "Resume",
    states: 71,
    invariant: "NoSubstitutedBoot",
    fields: [
      'phase = "pending"',
      "attempts = 1",
      "bootSelectionMatched = FALSE",
      "selectedOwner = 1",
      "selectedReceipt = 1",
      "locked = TRUE",
    ],
    additionalControls: [
      {
        name: "uncertain-replay",
        negative: true,
        invariant: "NoUncertainReplay",
        fields: [
          'phase = "pending"',
          "attempts = 2",
          "uncertain = TRUE",
          "bootSelectionMatched = TRUE",
          "authority = FALSE",
          "locked = TRUE",
        ],
      },
    ],
  },
  {
    // One start of a pool that is not running: two chained Development samples
    // (the second under the startup lease, a window after the first), Research's
    // three pre-lease samples, the content proofs, the tree recheck under the
    // lease and the pre-boot check, on a host that can fail and recover once,
    // and the recorded earlier sample that may replace Development's wait.
    // This configuration proves the root files under the lease: a start
    // without an early root files proof.
    name: "pool-start-admission",
    module: "PoolStart",
    states: 220_686,
    // Development's second sample taken before the startup lease.
    invariant: "SecondSampleUnderLease",
    fields: ['pc = "Proven"', 'profile = "development"'],
    additionalControls: [
      // The implementation's other path, a cleanly stopped pool's start: root files
      // proven in the window, rechecked under the lease.
      { name: "root-before-lease", negative: false, states: 277_194 },
      {
        name: "window-not-enforced",
        negative: true,
        invariant: "WindowRespected",
        fields: ['pc = "Qualified"', 'profile = "development"'],
      },
      {
        name: "unchained-recheck",
        negative: true,
        invariant: "ChainUnbroken",
        fields: ['pc = "Qualified"', "swapouts = 1"],
      },
      {
        name: "unchained-boot",
        negative: true,
        invariant: "BootBaselineIsLastSample",
        fields: ['pc = "BootAdmitted"', "baseline = <<1>>", "swapouts = 1"],
      },
      {
        name: "research-two-samples",
        negative: true,
        invariant: "ResearchThreeSamples",
        fields: ['pc = "Started"', 'profile = "research"', "vm = TRUE"],
      },
      {
        name: "root-unchecked",
        negative: true,
        invariant: "StartFromProvenRoot",
        fields: ['pc = "RootProven"', "rootOk = FALSE", "rootProved = TRUE"],
      },
      // Without the tree recheck under the lease, a tree that changed after
      // its proof before the lease is booted from.
      {
        name: "changed-tree-start",
        negative: true,
        invariant: "NoStartFromChangedTree",
        fields: [
          'pc = "Started"',
          "treeOk = FALSE",
          "treeProved = TRUE",
          "vm = TRUE",
        ],
      },
      {
        name: "development-start-reachable",
        negative: true,
        invariant: "NeverStartsDevelopment",
        fields: ['profile = "development"', "vm = TRUE"],
      },
      {
        name: "research-start-reachable",
        negative: true,
        invariant: "NeverStartsResearch",
        fields: ['profile = "research"', "vm = TRUE"],
      },
      {
        name: "moved-alias-start-reachable",
        negative: true,
        invariant: "NeverStartsOnMovedAlias",
        fields: ['alias = "moved"', "selected = 2", "vm = TRUE"],
      },
      // The first sample recorded without its predicate check.
      {
        name: "first-sample-unchecked",
        negative: true,
        invariant: "SamplesTakenOnPassingHost",
        fields: ['pc = "Opened"', "hostOk = FALSE"],
      },
      // The same for Development's sample under the lease ...
      {
        name: "second-sample-unchecked",
        negative: true,
        invariant: "SamplesTakenOnPassingHost",
        fields: [
          'pc = "Qualified"',
          'profile = "development"',
          "hostOk = FALSE",
        ],
      },
      // ... and for Research's second and third samples.
      {
        name: "research-sample-unchecked",
        negative: true,
        invariant: "SamplesTakenOnPassingHost",
        fields: ['pc = "Opened"', 'profile = "research"', "hostOk = FALSE"],
      },
      // What few samples do not see, as reachable facts: a start admitted
      // although the host failed between two of its accepted samples.
      {
        name: "development-dip-start-reachable",
        negative: true,
        invariant: "NeverStartsDevelopmentAcrossADip",
        fields: [
          'profile = "development"',
          "acrossDip = TRUE",
          "dips = 1",
          "vm = TRUE",
        ],
      },
      {
        name: "research-dip-start-reachable",
        negative: true,
        invariant: "NeverStartsResearchAcrossADip",
        fields: [
          'profile = "research"',
          "acrossDip = TRUE",
          "dips = 1",
          "vm = TRUE",
        ],
      },
      // The same between the last sample and the pre-boot observation.
      {
        name: "boot-dip-start-reachable",
        negative: true,
        invariant: "NeverStartsAcrossADipBeforeBoot",
        fields: ["bootAcrossDip = TRUE", "dips = 1", "vm = TRUE"],
      },
      // The pre-boot observation admitted without its predicate check ...
      {
        name: "boot-host-unchecked",
        negative: true,
        invariant: "BootSampleOnPassingHost",
        fields: ['pc = "BootAdmitted"', "hostOk = FALSE"],
      },
      // ... or without comparing its swapout count with the baseline.
      {
        name: "boot-swapouts-unchecked",
        negative: true,
        invariant: "BootSampleMatchesBaseline",
        fields: ['pc = "BootAdmitted"', "baseline = <<0>>", "swapouts = 1"],
      },
      // The record of an earlier passing sample that may replace the
      // admission wait. One control for each condition of its reuse ...
      {
        name: "reuse-other-boot",
        negative: true,
        invariant: "ReusedRecordSameBoot",
        fields: ['pc = "Qualified"', 'reusedBoot = "other"'],
      },
      {
        name: "reuse-too-young",
        negative: true,
        invariant: "WindowRespected",
        fields: [
          'pc = "Qualified"',
          'reusedBoot = "this"',
          'reusedAge = "young"',
        ],
      },
      {
        name: "reuse-too-old",
        negative: true,
        invariant: "ReusedRecordWithinBound",
        fields: [
          'pc = "Qualified"',
          'reusedBoot = "this"',
          'reusedAge = "old"',
        ],
      },
      {
        name: "reuse-changed-count",
        negative: true,
        invariant: "ReusedRecordSameSwapouts",
        fields: [
          'pc = "Qualified"',
          'reusedBoot = "this"',
          "reusedSwap = 0",
          "swapouts = 1",
        ],
      },
      // ... and one for its writer: a failing sample recorded.
      {
        name: "record-unchecked",
        negative: true,
        invariant: "RecordsFromPassingSamples",
        fields: ['recBoot = "this"', "recOk = FALSE", "hostOk = FALSE"],
      },
      // Reachable: a start that replaced its wait with a record, one that
      // found an unusable record and waited as before, and the weakening of
      // reuse (the host failed between the recorded sample and the leased one).
      {
        name: "reuse-start-reachable",
        negative: true,
        invariant: "NeverStartsOnReuse",
        fields: ['reusedBoot = "this"', 'reusedAge = "ok"', "vm = TRUE"],
      },
      {
        name: "reuse-miss-start-reachable",
        negative: true,
        invariant: "NeverStartsPastAnUnusableRecord",
        fields: ['reusedBoot = "none"', "missed = TRUE", "vm = TRUE"],
      },
      {
        name: "reuse-dip-start-reachable",
        negative: true,
        invariant: "NeverStartsOnReuseAcrossADip",
        fields: [
          'reusedBoot = "this"',
          "reusedDip = TRUE",
          "dips = 1",
          "vm = TRUE",
        ],
      },
    ],
  },
  {
    name: "multi-root-share",
    module: "Shares",
    states: 55,
    invariant: "OwnShareOnly",
    ...sharesWitnesses(sharesOwnShareViolations),
    additionalControls: [
      {
        name: "unfenced-boot",
        negative: true,
        invariant: "RunningMountsAudited",
        ...sharesWitnesses(sharesUnfencedBootViolations),
      },
      {
        name: "owner-first",
        negative: true,
        invariant: "OwnerNeverAhead",
        ...sharesWitnesses(sharesOwnerFirstViolations),
      },
      {
        name: "referenced-removal",
        negative: true,
        invariant: "ReferencedSharesKept",
        ...sharesWitnesses(sharesReferencedRemovalViolations),
      },
    ],
  },
  {
    name: "dependency-rebind",
    module: "Rebind",
    states: 21,
    invariant: "NoEarlyAdmission",
    fields: [
      'phase = "active"',
      "admitted = TRUE",
      "revoked = {}",
      "streams = {1, 2}",
      "committed = FALSE",
    ],
    additionalControls: [
      { name: "mixed-completed", negative: false, states: 19 },
      { name: "all-completed", negative: false, states: 18 },
      { name: "refused-readiness", negative: false, states: 2 },
      { name: "refused-failed-completed", negative: false, states: 2 },
      {
        name: "terminal-reuse",
        module: "TerminalReuse",
        negative: false,
        states: 82,
      },
      {
        name: "premature-terminal-reuse",
        module: "TerminalReuse",
        negative: true,
        invariant: "NoPrematureNewGrant",
        fields: [
          'phase = "one-off"',
          "grants = {3}",
          "committed = FALSE",
          "slotReady = FALSE",
          "fenced = TRUE",
        ],
      },
      {
        name: "wrong-readiness",
        negative: true,
        invariant: "NoWrongTerminalReadiness",
        fields: [
          'phase = "reviewed"',
          "completed = {2}",
          "reviewed = TRUE",
          "admitted = FALSE",
        ],
      },
      {
        name: "failed-completed",
        negative: true,
        invariant: "NoWrongTerminalReadiness",
        fields: [
          'phase = "reviewed"',
          "completed = {2}",
          "reviewed = TRUE",
          "admitted = FALSE",
        ],
      },
    ],
  },
  {
    // apps/desktop/core/src/config_edit/buffer.rs: the desktop Config draft.
    // A save replaces only the version the user saw (Base or the version
    // chosen with Keep mine), a dirty draft is never reloaded quietly, and
    // an unchanged draft writes nothing, and quitting with edits needs
    // Discard or a Save all that left the draft clean.
    name: "config-draft",
    module: "ConfigDraft",
    states: 2702,
    invariant: "NoBlindOverwrite",
    fields: ["draft = 3", "blind = TRUE", "base = 3", "disk = 3", "mine = -3"],
    // Several saves overwrite blindly once the save trusts its last check: the
    // witness is the save after an outside write and an edit. With two workers
    // a loaded host reported other ones first (a save after an outside delete,
    // after an edit and then an outside write, or one step later after two
    // outside writes) in 63 of 320 runs (HACK-2999). One worker reports the
    // witness every time.
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "quiet-reload-dirty",
        negative: true,
        workers: 1,
        invariant: "EditsKept",
        fields: ["draft = 2", "base = 2", "mine = 3", "disk = 2"],
      },
      {
        name: "keep-mine-any",
        negative: true,
        workers: 1,
        invariant: "NoBlindOverwrite",
        fields: ["blind = TRUE", "armed = -1", "chosen = -1", "disk = 3"],
      },
      {
        name: "noop-writes",
        negative: true,
        workers: 1,
        invariant: "NoopWritesNothing",
        fields: ["draft = 1", "bogus = TRUE", "disk = 1"],
      },
      {
        name: "quit-before-clean",
        negative: true,
        workers: 1,
        invariant: "QuitKeepsEdits",
        fields: [
          'quit = "exited"',
          "discarded = FALSE",
          "draft = 3",
          "base = 1",
          "outside = 2",
        ],
      },
    ],
  },
  {
    // src/lib/global-logging.ts and `hack global install/up`: the logging
    // stack is opt-in; a home that had it keeps it, a new one never starts
    // it unasked, and turning it off never removes its logs.
    name: "global-logging-optin",
    module: "LoggingOptIn",
    states: 1014,
    invariant: "FreshNeverStartsUnasked",
    fields: [
      "existing = FALSE",
      "asked = FALSE",
      "running = TRUE",
      'setting = "unset"',
    ],
    alternativeWitnesses: [
      ["existing = FALSE", "asked = FALSE", "running = TRUE", 'setting = "on"'],
    ],
    additionalControls: [
      {
        name: "legacy-unset-off",
        negative: true,
        invariant: "ExistingHomeKept",
        fields: ["existing = TRUE", 'setting = "unset"', "running = FALSE"],
      },
      {
        name: "off-removes-volumes",
        negative: true,
        invariant: "NoSurpriseDataLoss",
        fields: ["prevData = TRUE", "data = FALSE", 'setting = "off"'],
        alternativeWitnesses: [
          [
            "prevData = TRUE",
            "data = FALSE",
            'setting = "unset"',
            'last = "upFlag"',
            "running = FALSE",
          ],
          [
            "prevData = TRUE",
            "data = FALSE",
            'setting = "on"',
            'last = "upFlag"',
            "running = FALSE",
          ],
          [
            "prevData = TRUE",
            "data = FALSE",
            'setting = "unset"',
            'last = "install"',
            "running = FALSE",
          ],
          [
            "prevData = TRUE",
            "data = FALSE",
            'setting = "unset"',
            'last = "up"',
            "running = FALSE",
          ],
        ],
      },
      {
        // The first start does not save an existing home's choice: with its
        // logging directory moved aside, the next start turns it off.
        name: "decision-not-saved",
        negative: true,
        invariant: "ExistingHomeKept",
        fields: [
          "existing = TRUE",
          'setting = "unset"',
          "dir = FALSE",
          "running = FALSE",
        ],
      },
      {
        // A failed save of `--logging` that is not reported: the stack runs
        // with the setting still off, and nothing told the user.
        name: "unsaved-silent",
        negative: true,
        invariant: "OffMeansStopped",
        fields: ['setting = "off"', "unsaved = FALSE", "running = TRUE"],
      },
    ],
  },
  {
    name: "cli-compose-hooks",
    module: "CliComposeHooks",
    states: 196,
    negativeWorkers: 1,
    invariant: "Journaled",
    fields: ['evidence = "none"', "calls = 1"],
    additionalControls: [
      {
        name: "anchor",
        negative: true,
        workers: 1,
        invariant: "Journaled",
        fields: ['evidence = "foreign"', "calls = 1"],
      },
      {
        name: "binding",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "edited"', "calls = 1"],
      },
      {
        name: "recovery",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "recovery"', "calls = 1"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "previous"', "calls = 1"],
      },
      {
        name: "terminal",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ["terminal = TRUE", 'result = "cancelled"'],
      },
      {
        name: "forget",
        negative: true,
        workers: 1,
        invariant: "Uncertain",
        fields: ['step = "decide"', 'marker = "none"'],
      },
      {
        name: "pending",
        negative: true,
        workers: 1,
        invariant: "Retained",
        fields: ['result = "failed"', "pending = FALSE"],
      },
      {
        name: "fallback",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ["retreat = TRUE", 'result = "timeout"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ["calls = 2", 'step = "done"'],
      },
      {
        name: "stale",
        negative: true,
        workers: 1,
        invariant: "Verified",
        fields: ['changed = "identity"', "advance = TRUE"],
      },
      {
        name: "ready",
        negative: true,
        workers: 1,
        invariant: "Verified",
        fields: ['changed = "readiness"', 'phase = "after"', "advance = TRUE"],
      },
      {
        name: "exit",
        negative: true,
        workers: 1,
        invariant: "Verified",
        fields: ['result = "failed"', "advance = TRUE"],
      },
      {
        name: "unbound",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "unbound"', "calls = 1"],
      },
      {
        name: "repeat",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "stopped"', "calls = 1"],
      },
      {
        name: "erase",
        negative: true,
        workers: 1,
        invariant: "Replaced",
        fields: ['result = "lost"', 'marker = "none"'],
      },
      {
        name: "generated",
        negative: true,
        workers: 1,
        invariant: "Progress",
        fields: [
          "advance = FALSE",
          'phase = "before"',
          'changed = "generated"',
        ],
      },
    ],
  },
  {
    name: "cli-direct-background",
    module: "CliDirectBackground",
    states: 276,
    negativeWorkers: 1,
    invariant: "OriginalRun",
    fields: ['pin = "changed"', "sends = 1"],
    additionalControls: [
      {
        name: "link",
        negative: true,
        workers: 1,
        invariant: "VisibleClaim",
        fields: ['publication = "both"', "retried = TRUE", "reused = FALSE"],
      },
      {
        name: "trust",
        negative: true,
        workers: 1,
        invariant: "RejectAlias",
        fields: ['publication = "alias"', "reused = TRUE"],
      },
      {
        name: "frame",
        negative: true,
        workers: 1,
        invariant: "PrivateInput",
        fields: ["sends = 1", 'phase = "running"'],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ["retried = TRUE", "sends = 2"],
      },
      {
        name: "omit",
        negative: true,
        workers: 1,
        invariant: "CanRun",
        fields: ['pin = "original"', "sends = 0"],
      },
      {
        name: "guess",
        negative: true,
        workers: 1,
        invariant: "SuccessNeedsAck",
        fields: ["ack = FALSE", 'outcome = "succeeded"'],
      },
      {
        name: "forget",
        negative: true,
        workers: 1,
        invariant: "RetainUncertain",
        fields: ["held = FALSE", "ack = FALSE", "sends = 1"],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "RetainUncertain",
        fields: ["held = FALSE", "cancel = TRUE", "sends = 1"],
      },
      {
        name: "keep",
        negative: true,
        workers: 1,
        invariant: "ReleaseKnown",
        fields: ["held = TRUE", "ack = TRUE", "cancel = FALSE"],
      },
    ],
  },
  {
    name: "cli-direct-resume",
    module: "CliDirectResume",
    states: 122,
    negativeWorkers: 1,
    invariant: "BeforeRequest",
    fields: ['binding = "wrongPort"', "sent = 1"],
    additionalControls: [
      {
        name: "peer",
        negative: true,
        workers: 1,
        invariant: "CanResume",
        fields: ['client = "peer"', "sent = 0"],
      },
      {
        name: "stale",
        negative: true,
        workers: 1,
        invariant: "LiveLease",
        fields: ['lease = "replaced"', 'step = "sent"'],
      },
      {
        name: "released",
        negative: true,
        workers: 1,
        invariant: "LiveLease",
        fields: ['lease = "released"', 'step = "sent"'],
      },
      {
        name: "unverified",
        negative: true,
        workers: 1,
        invariant: "LiveLease",
        fields: ['lease = "unverified"', 'step = "sent"'],
      },
      {
        name: "released-ready",
        negative: true,
        workers: 1,
        invariant: "StillHeld",
        fields: ['lease = "released"', "serving = TRUE"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ['outcome = "lost"', "sent = 2"],
      },
      {
        name: "listener",
        negative: true,
        workers: 1,
        invariant: "SameListener",
        fields: ['outcome = "wrongListener"', "serving = TRUE"],
      },
      {
        name: "missing",
        negative: true,
        workers: 1,
        invariant: "StillHeld",
        fields: ['lease = "missing"', "serving = TRUE"],
      },
      {
        name: "drop",
        negative: true,
        workers: 1,
        invariant: "ReportReady",
        fields: ['client = "peer"', 'outcome = "verified"', "serving = FALSE"],
      },
    ],
  },
  {
    name: "cli-direct-lock",
    module: "CliDirectLock",
    states: 471_286,
    negativeWorkers: 1,
    invariant: "UnprovenStays",
    fields: ['pc = <<"open", "heir", "start">>', "path = 1", "mark = {}"],
    additionalControls: [
      { name: "generations", negative: false, states: 431_233 },
      {
        name: "generation",
        negative: true,
        workers: 1,
        invariant: "LaterStays",
        fields: ["path = 2", "seen = <<0, 0, 1, 0>>"],
      },
      {
        name: "unshared",
        negative: true,
        workers: 1,
        invariant: "NothingStolen",
        fields: ['req = <<"run", "none", "none">>', "stolen = TRUE"],
      },
      {
        name: "shallow",
        negative: true,
        workers: 1,
        invariant: "NothingStolen",
        fields: ['cmd = <<"run", "none", "none">>', "stolen = TRUE"],
      },
      {
        name: "covered",
        negative: true,
        workers: 1,
        invariant: "NothingStolen",
        fields: ['hook = <<"run", "none", "none">>', "stolen = TRUE"],
      },
      {
        name: "ownerless",
        negative: true,
        workers: 1,
        invariant: "UnprovenStays",
        fields: ['pc = <<"heir", "start", "open">>', "mark = {}"],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "UnprovenStays",
        fields: ['pc = <<"open", "heir", "start">>', "mark = {}"],
      },
      {
        name: "bare",
        negative: true,
        workers: 1,
        invariant: "NeverStranded",
        fields: ['pc = <<"dead", "start", "start">>', "mark = {}"],
      },
      {
        name: "swapped",
        negative: true,
        workers: 1,
        invariant: "OneHeir",
        fields: ['pc = <<"done", "heir", "start">>', "path = 0"],
      },
      {
        name: "leak",
        negative: true,
        workers: 1,
        invariant: "CanSettle",
        fields: ['lock = <<{<<"vm", 1>>}, {}, {}>>', "mark = {1}"],
      },
    ],
  },
  {
    name: "cli-direct-project",
    module: "CliDirectProject",
    states: 2450,
    negativeWorkers: 1,
    invariant: "PoolBeforeOwnership",
    fields: ["pool = TRUE", "sends = 1"],
    additionalControls: [
      {
        name: "early-idle",
        negative: true,
        workers: 1,
        invariant: "HoldAttempt",
        fields: ['receipt = "interrupted"', 'phase = "idle"'],
      },
      {
        name: "missing-owner",
        negative: true,
        workers: 1,
        invariant: "FinishAttempt",
        fields: ['step = "retried"', 'token = "absent"', 'helper = "pending"'],
      },
      {
        name: "uncommitted",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "uncommitted"'],
      },
      {
        name: "prior-run",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "priorRun"'],
      },
      {
        name: "resume-stale",
        negative: true,
        workers: 1,
        invariant: "ResumeLive",
        fields: ['step = "restart"', 'session = "replaced"'],
      },
      {
        name: "erase",
        negative: true,
        workers: 1,
        invariant: "RetainedLedger",
        fields: ['step = "retry"', 'helper = "lost"'],
      },
      {
        name: "unbound",
        negative: true,
        workers: 1,
        invariant: "SameClaim",
        fields: ['step = "retried"', 'helper = "released"'],
      },
      {
        name: "unconfirmed",
        negative: true,
        workers: 1,
        invariant: "VerifiedOwner",
        fields: ['step = "retried"', 'token = "pending"'],
      },
      {
        name: "reissue",
        negative: true,
        workers: 1,
        invariant: "NoHookReplay",
        fields: ['step = "retried"', "readyChecks = 2"],
      },
      {
        name: "superseded",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "superseded"'],
      },
      {
        name: "abandon",
        negative: true,
        workers: 1,
        invariant: "Withdrawal",
        fields: ["sends = 0", 'token = "pending"'],
      },
      {
        name: "dependent",
        negative: true,
        workers: 1,
        invariant: "NoDependents",
        fields: ["retired = FALSE", 'helper = "released"'],
      },
      {
        name: "stale",
        negative: true,
        workers: 1,
        invariant: "SameClaim",
        fields: ['epoch = "replaced"', 'helper = "released"'],
      },
      {
        name: "collision",
        negative: true,
        workers: 1,
        invariant: "HostValues",
        fields: ['target = "global"', 'payload = "override"'],
      },
      {
        name: "omit",
        negative: true,
        workers: 1,
        invariant: "HostValues",
        fields: ['target = "override"', 'payload = "global"'],
      },
      {
        name: "swapped",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "swapped"'],
      },
      {
        name: "duplicate",
        negative: true,
        workers: 1,
        invariant: "SingleProcess",
        fields: ["starts = 2"],
      },
      {
        name: "premature",
        negative: true,
        workers: 1,
        invariant: "StopFirst",
        fields: ["retired = TRUE", "stopped = FALSE"],
      },
      {
        name: "foreign",
        negative: true,
        workers: 1,
        invariant: "OwnedProcess",
        fields: ['session = "replaced"', "retired = TRUE"],
      },
      {
        name: "peer",
        negative: true,
        workers: 1,
        invariant: "SamePeer",
        fields: ['peer = "substituted"', "frames = 1"],
      },
      {
        name: "scope",
        negative: true,
        workers: 1,
        invariant: "HostValues",
        fields: ['payload = "service"'],
      },
      {
        name: "key",
        negative: true,
        workers: 1,
        invariant: "HostValues",
        fields: ['payload = "key"'],
      },
      {
        name: "redeliver",
        negative: true,
        workers: 1,
        invariant: "OneFrame",
        fields: ["frames = 2", 'receipt = "lost"'],
      },
      {
        name: "changed",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "changed"'],
      },
      {
        name: "lost",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "lost"'],
      },
      {
        name: "cancelled",
        negative: true,
        workers: 1,
        invariant: "CurrentInputs",
        fields: ["sends = 1", 'receipt = "cancelled"'],
      },
      {
        name: "before",
        negative: true,
        workers: 1,
        invariant: "ValidBefore",
        fields: ["sends = 1", "permitted = FALSE"],
      },
      {
        name: "after",
        negative: true,
        workers: 1,
        invariant: "ReadyAfter",
        fields: ['step = "running"', "passed = FALSE"],
      },
      {
        name: "hooks",
        negative: true,
        workers: 1,
        invariant: "NoHookReplay",
        fields: ["readyChecks = 2"],
      },
      {
        name: "race",
        negative: true,
        workers: 1,
        invariant: "AfterRollback",
        fields: ['step = "inspect"', 'reply = "rollback"'],
      },
      {
        name: "guess",
        negative: true,
        workers: 1,
        invariant: "PoolBeforeOwnership",
        fields: ['choice = "unknown"', "pool = TRUE"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["sends = 2", 'step = "answer"'],
      },
      {
        name: "pin",
        negative: true,
        workers: 1,
        invariant: "SameAttempt",
        fields: ['observed = "replaced"', 'step = "stop"'],
      },
      {
        name: "boot",
        negative: true,
        workers: 1,
        invariant: "SameAttempt",
        fields: ['observed = "otherBoot"', 'step = "stop"'],
      },
      {
        name: "unknown",
        negative: true,
        workers: 1,
        invariant: "SameAttempt",
        fields: ['observed = "unknown"', 'step = "stop"'],
      },
      {
        name: "restart",
        negative: true,
        workers: 1,
        invariant: "SameBoot",
        fields: ['phase = "running"', "guest = 3"],
      },
      {
        name: "idle",
        negative: true,
        workers: 1,
        invariant: "NoFalseIdle",
        fields: ['phase = "idle"', "stopped = FALSE"],
      },
      {
        name: "token",
        negative: true,
        workers: 1,
        invariant: "Acknowledged",
        fields: ['token = "complete"', "stopped = FALSE"],
      },
      {
        name: "data",
        negative: true,
        workers: 1,
        invariant: "Retained",
        fields: ["data = FALSE", 'observed = "same"'],
      },
      {
        name: "reopen",
        negative: true,
        workers: 1,
        invariant: "Retained",
        fields: ['owner = "new"', "attempt = 2"],
      },
    ],
  },
  {
    name: "cli-authored-environment",
    module: "CliAuthoredEnvironment",
    states: 2482,
    negativeWorkers: 1,
    invariant: "NoGuess",
    fields: ['record = "absent"', 'names = "layer"', 'choice = "plain"'],
    additionalControls: [
      {
        name: "process-controller",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: [
          'op = "hostProcess"',
          'change = "controller"',
          'step = "ready"',
        ],
      },
      {
        name: "process-attempt",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['op = "hostProcess"', 'change = "attempt"', 'step = "ready"'],
      },
      {
        name: "process-listener",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['op = "hostProcess"', 'change = "listener"', 'step = "ready"'],
      },
      {
        name: "process-peer",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: [
          'op = "hostProcess"',
          'guest = "wrongController"',
          'step = "ready"',
        ],
      },
      {
        name: "process-session",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: [
          'op = "hostProcess"',
          'frame = {"A", "B", "session"}',
          'step = "sent"',
        ],
      },
      {
        name: "hook-lease",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['op = "hookWorker"', 'change = "hookLease"', 'step = "ready"'],
      },
      {
        name: "hook-plan",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['op = "hookWorker"', 'change = "hookPlan"', 'step = "ready"'],
      },
      {
        name: "winner",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['op = "hookWorker"', 'change = "winner"', 'step = "ready"'],
      },
      {
        name: "hook-owner",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['op = "hookWorker"', 'guest = "wrongOwner"', 'step = "ready"'],
      },
      {
        name: "hook-name",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['op = "hookWorker"', 'frame = {"K"}', 'step = "sent"'],
      },
      {
        name: "hook-extra",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: [
          'op = "hookWorker"',
          'frame = {"peer", "slot"}',
          'step = "sent"',
        ],
      },
      {
        name: "host-guest",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: [
          'op = "directStart"',
          'frame = {"K", "slot"}',
          'step = "sent"',
        ],
      },
      {
        name: "nested",
        negative: true,
        workers: 1,
        invariant: "Proceed",
        fields: ['names = "nested"', 'choice = "defer"', 'step = "done"'],
      },
      {
        name: "nested-layer",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['names = "nested"', 'change = "layer"', 'result = "plain"'],
      },
      {
        name: "nested-checkout",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['names = "nested"', 'change = "checkout"', 'result = "plain"'],
      },
      {
        name: "unverified",
        negative: true,
        workers: 1,
        invariant: "NoGuess",
        fields: ['names = "unverified"', 'choice = "managed"'],
      },
      {
        name: "isolated",
        negative: true,
        workers: 1,
        invariant: "ValueFree",
        fields: ['names = "isolated"', "readValues = TRUE"],
      },
      {
        name: "return-link",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: [
          'names = "inherited"',
          'change = "returnLink"',
          'step = "ready"',
        ],
      },
      {
        name: "foreign",
        negative: true,
        workers: 1,
        invariant: "NoGuess",
        fields: ['record = "foreign"', 'names = "layer"', 'choice = "plain"'],
      },
      {
        name: "name",
        negative: true,
        workers: 1,
        invariant: "NoGuess",
        fields: ['names = "ambiguous"', 'choice = "plain"'],
      },
      {
        name: "eligibility",
        negative: true,
        workers: 1,
        invariant: "NoGuess",
        fields: ["eligible = FALSE", 'choice = "plain"'],
      },
      {
        name: "uncertain",
        negative: true,
        workers: 1,
        invariant: "Refusal",
        fields: ['record = "uncertain"', 'choice = "unrecorded"'],
      },
      {
        name: "current",
        negative: true,
        workers: 1,
        invariant: "Refusal",
        fields: ['record = "current"', 'choice = "unrecorded"'],
      },
      {
        name: "read",
        negative: true,
        workers: 1,
        invariant: "ValueFree",
        fields: ['names = "layer"', "readValues = TRUE"],
      },
      {
        name: "record",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "record"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "receipt",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "receipt"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "binary",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "binary"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "checkout",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "checkout"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "layer",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "layer"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "send",
        negative: true,
        workers: 1,
        invariant: "NoSend",
        fields: ['result = "unrecorded"', "sends = 1"],
      },
      {
        name: "attach",
        negative: true,
        workers: 1,
        invariant: "Terminal",
        fields: ['result = "unrecorded"', "attached = TRUE"],
      },
      {
        name: "primary",
        negative: true,
        workers: 1,
        invariant: "NoGuess",
        fields: ['names = "inherited"', 'choice = "plain"'],
      },
      {
        name: "role",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "role"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "reader",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "reader"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "credential",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['result = "managed"', 'step = "sent"'],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "cancel"', 'step = "ready"', 'result = "managed"'],
      },
      {
        name: "extra",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['result = "managed"', 'step = "sent"'],
      },
      {
        name: "empty",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['result = "managed"', "frame = {}"],
      },
      {
        name: "remap",
        negative: true,
        workers: 1,
        invariant: "SourceKeys",
        fields: ['result = "managed"', 'step = "done"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['outcome = "unknown"', "sends = 2"],
      },
      {
        name: "restore",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ["attached = TRUE", "restored = FALSE", 'step = "done"'],
      },
      {
        name: "warn",
        negative: true,
        workers: 1,
        invariant: "Advice",
        fields: ["warning = TRUE", 'outcome = "unknown"'],
      },
      {
        name: "binding",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "binding"', 'result = "managed"'],
      },
      {
        name: "overlay",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "overlay"', 'result = "managed"'],
      },
      {
        name: "profile",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "profile"', 'result = "managed"'],
      },
      {
        name: "premap",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['op = "directStart"', 'result = "managed"'],
      },
      {
        name: "fallback",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ['change = "binding"', 'result = "defer"'],
      },
      {
        name: "early",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['step = "pin"', "sends = 0"],
      },
      {
        name: "unsupported",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['guest = "unsupported"', 'step = "ready"'],
      },
      {
        name: "wrong-boot",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['guest = "wrongBoot"', 'step = "ready"'],
      },
      {
        name: "wrong-pid",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['guest = "wrongPid"', 'step = "ready"'],
      },
      {
        name: "generation",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['change = "generation"', 'result = "managed"'],
      },
      {
        name: "disarm",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: [
          'op = "directTty"',
          'outcome = "cancelled"',
          "sends = 0",
          "restored = FALSE",
        ],
      },
      {
        name: "reuse",
        negative: true,
        workers: 1,
        invariant: "Isolated",
        fields: ['op = "directRun"', 'layer = "service"', "sends = 1"],
      },
    ],
  },
  {
    name: "cli-authored-selection",
    module: "CliAuthoredSelection",
    states: 2473,
    negativeWorkers: 1,
    invariant: "ReadyOnly",
    fields: ['held = "pending"', "offered = TRUE"],
    additionalControls: [
      {
        name: "foreign",
        negative: true,
        workers: 1,
        invariant: "Identity",
        fields: ['intent = "foreign"', 'phase = "held"'],
      },
      {
        name: "invalid",
        negative: true,
        workers: 1,
        invariant: "Identity",
        fields: ['intent = "invalid"', 'phase = "held"'],
      },
      {
        name: "mismatch",
        negative: true,
        workers: 1,
        invariant: "Identity",
        fields: ['intent = "mismatch"', 'phase = "held"'],
      },
      {
        name: "sibling",
        negative: true,
        workers: 1,
        invariant: "NoBorrow",
        fields: ['intent = "sibling"', 'held = "pending"'],
      },
      {
        name: "empty",
        negative: true,
        workers: 1,
        invariant: "NoFalseEmpty",
        fields: ['intent = "valid"', 'held = "absent"'],
      },
      {
        name: "admission",
        negative: true,
        workers: 1,
        invariant: "NoFalseEmpty",
        fields: ["admission = TRUE", 'held = "absent"'],
      },
      {
        name: "publish",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "publish"', 'phase = "checked"'],
      },
      {
        name: "rename",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "rename"', 'phase = "checked"'],
      },
      {
        name: "edit",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "edit"', 'phase = "checked"'],
      },
      {
        name: "lock",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "lock"', 'phase = "checked"'],
      },
      {
        name: "recover",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "recover"', 'phase = "checked"'],
      },
      {
        name: "admit",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "admit"', 'phase = "checked"'],
      },
      {
        name: "root",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "root"', 'phase = "checked"'],
      },
      {
        name: "owner",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['op = "owner"', 'held = "pending"', 'answer = "empty-check"'],
      },
      {
        name: "logs",
        negative: true,
        workers: 1,
        invariant: "ClosedLogs",
        fields: ['op = "logs"', 'phase = "done"'],
      },
      {
        name: "explain",
        negative: true,
        workers: 1,
        invariant: "Explain",
        fields: ['held = "pending"', 'answer = "not-started"'],
      },
      {
        name: "authority",
        negative: true,
        workers: 1,
        invariant: "Authority",
        fields: ['setting = "unsafe"', 'step = "prepared"'],
      },
      {
        name: "preference",
        negative: true,
        workers: 1,
        invariant: "Preferred",
        fields: ['route = "alias"', 'host = "first"'],
      },
      {
        name: "unserved",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['host = "third"', "display = TRUE"],
      },
      {
        name: "partial",
        negative: true,
        workers: 1,
        invariant: "FrontendPort",
        fields: ['setting = "partial"', 'port = "machine"'],
      },
      {
        name: "upstream",
        negative: true,
        workers: 1,
        invariant: "FrontendPort",
        fields: ['port = "service"', "display = TRUE"],
      },
      {
        name: "port-change",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "port-change"', "display = TRUE"],
      },
      {
        name: "host-change",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "host-change"', "display = TRUE"],
      },
      {
        name: "changed-receipt",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "changed-receipt"', "display = TRUE"],
      },
      {
        name: "foreign-reply",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "foreign-reply"', "display = TRUE"],
      },
      {
        name: "stopped",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "stopped"', "display = TRUE"],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Served",
        fields: ['outcome = "cancel"', "display = TRUE"],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "OneRead",
        fields: ['outcome = "foreign-reply"', "reads = 2"],
      },
    ],
  },
  {
    name: "cli-command-timings",
    module: "CliCommandTimings",
    states: 444,
    negativeWorkers: 1,
    invariant: "Delayed",
    fields: ['phase = "observed"', 'file = "created"'],
    additionalControls: [
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Transfer",
        fields: ['input = "unknown"', "stops = 1", 'result = "transfer"'],
      },
      {
        name: "exists",
        negative: true,
        workers: 1,
        invariant: "Exclusive",
        fields: ['event = "exists"', 'file = "created"'],
      },
      {
        name: "replaced",
        negative: true,
        workers: 1,
        invariant: "Exclusive",
        fields: ['event = "replaced"', 'file = "created"'],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Cancelled",
        fields: ['result = "cancelled"', 'file = "created"'],
      },
      {
        name: "write",
        negative: true,
        workers: 1,
        invariant: "Transfer",
        fields: ['file = "partial"', 'result = "transfer"'],
      },
      {
        name: "disabled",
        negative: true,
        workers: 1,
        invariant: "Disabled",
        fields: ['mode = "off"', 'phase = "render"'],
      },
      {
        name: "probe",
        negative: true,
        workers: 1,
        invariant: "Outcome",
        fields: ['probe = "error"', 'result = "ok"', 'root = "error"'],
      },
      {
        name: "drift",
        negative: true,
        workers: 1,
        invariant: "Outcome",
        fields: ['input = "drift"', 'result = "error"', 'root = "ok"'],
      },
      {
        name: "warning",
        negative: true,
        workers: 1,
        invariant: "Streams",
        fields: ['file = "warning"', 'phase = "done"'],
      },
      {
        name: "inline",
        negative: true,
        workers: 1,
        invariant: "Streams",
        fields: ['display = "stdout"', 'phase = "done"'],
      },
      {
        name: "order",
        negative: true,
        workers: 1,
        invariant: "Ordering",
        fields: ['result = "error"', 'display = "after"'],
      },
    ],
  },
  {
    name: "cli-authored-owner",
    module: "CliAuthoredOwner",
    states: 986,
    negativeWorkers: 1,
    invariant: "Once",
    fields: ["sends = 2", 'event = "lostReply"'],
    additionalControls: [
      {
        name: "pool-release",
        negative: true,
        workers: 1,
        invariant: "RefusalFrame",
        fields: ['event = "releaseBlocked"', 'phase = "readDenial"'],
      },
      {
        name: "pool-image",
        negative: true,
        workers: 1,
        invariant: "RefusalFrame",
        fields: ['event = "imageReply"', 'phase = "readDenial"'],
      },
      {
        name: "pool-lost",
        negative: true,
        workers: 1,
        invariant: "RefusalFrame",
        fields: ['event = "missingDenial"', 'phase = "readDenial"'],
      },
      {
        name: "pool-invalid",
        negative: true,
        workers: 1,
        invariant: "RefusalFrame",
        fields: ['event = "invalidFrame"', 'phase = "reap"'],
      },
      {
        name: "pool-exit",
        negative: true,
        workers: 1,
        invariant: "RefusalOutcome",
        fields: ['event = "workerFailed"', 'phase = "done"'],
      },
      {
        name: "pool-extra",
        negative: true,
        workers: 1,
        invariant: "RefusalOutcome",
        fields: ['event = "writerOpen"', 'phase = "done"'],
      },
      {
        name: "pool-cancel",
        negative: true,
        workers: 1,
        invariant: "RefusalOutcome",
        fields: ['event = "cancelRefusal"', 'phase = "done"'],
      },
      {
        name: "pool-silenced",
        negative: true,
        workers: 1,
        invariant: "RefusalOutcome",
        fields: ['event = "denied"', 'phase = "done"'],
      },
      {
        name: "https-old-lease",
        negative: true,
        workers: 1,
        invariant: "RouteSelection",
        fields: ['event = "oldLease"'],
      },
      {
        name: "https-changed-caddy",
        negative: true,
        workers: 1,
        invariant: "RouteSelection",
        fields: ['event = "changedCaddy"'],
      },
      {
        name: "https-no-lease-record",
        negative: true,
        workers: 1,
        invariant: "Recorded",
        fields: ['event = "noLeaseRecord"', 'phase = "acquireLease"'],
      },
      {
        name: "https-different-owner",
        negative: true,
        workers: 1,
        invariant: "Matched",
        fields: ['event = "differentOwner"', 'phase = "probe"'],
      },
      {
        name: "https-alias-failed",
        negative: true,
        workers: 1,
        invariant: "Serving",
        fields: ['event = "aliasFailed"', 'phase = "publish"'],
      },
      {
        name: "https-lost-lease",
        negative: true,
        workers: 1,
        invariant: "Serving",
        fields: ['event = "lostLease"', 'phase = "publish"'],
      },
      {
        name: "https-unconfirmed-removal",
        negative: true,
        workers: 1,
        invariant: "Journal",
        fields: ['event = "unconfirmedRemoval"', 'phase = "release"'],
      },
      {
        name: "https-lost-release",
        negative: true,
        workers: 1,
        invariant: "Released",
        fields: ['event = "lostRelease"', "retired = TRUE"],
      },
      {
        name: "unreadable-key",
        negative: true,
        workers: 1,
        invariant: "KeyReady",
        fields: ['event = "invalidKey"', 'phase = "stop"'],
      },
      {
        name: "changed-key",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "changedKey"', "sends = 1"],
      },
      {
        name: "wrong-manifest",
        negative: true,
        workers: 1,
        invariant: "Manifest",
        fields: ['event = "wrongManifest"', "intent = TRUE"],
      },
      {
        name: "child",
        negative: true,
        workers: 1,
        invariant: "Channel",
        fields: ['event = "unconfirmedChild"', "sends = 1"],
      },
      {
        name: "channel",
        negative: true,
        workers: 1,
        invariant: "Channel",
        fields: ['event = "channelLost"', "sends = 1"],
      },
      {
        name: "witness",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "changedWitness"', "sends = 1"],
      },
      {
        name: "hangup",
        negative: true,
        workers: 1,
        invariant: "Attached",
        fields: ['event = "hangup"', "signaled = FALSE"],
      },
      {
        name: "stale-hangup",
        negative: true,
        workers: 1,
        invariant: "Attached",
        fields: ['event = "staleHangup"', "signaled = TRUE"],
      },
      {
        name: "detached-exit",
        negative: true,
        workers: 1,
        invariant: "Attached",
        fields: ['event = "detachedExit"', "signaled = TRUE"],
      },
      {
        name: "no-ack",
        negative: true,
        workers: 1,
        invariant: "Replacement",
        fields: ['event = "noAck"', 'phase = "offer"'],
      },
      {
        name: "still-present",
        negative: true,
        workers: 1,
        invariant: "Replacement",
        fields: ['event = "stillPresent"', 'phase = "offer"'],
      },
      {
        name: "changed-before-start",
        negative: true,
        workers: 1,
        invariant: "Replacement",
        fields: ['event = "changedBeforeStart"', 'phase = "offer"'],
      },
      {
        name: "grant",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["grant = FALSE", 'phase = "acquire"'],
      },
      {
        name: "share",
        negative: true,
        workers: 1,
        invariant: "Machine",
        fields: ['boot = "unapproved"', 'event = "unsafeShare"'],
      },
      {
        name: "busy",
        negative: true,
        workers: 1,
        invariant: "Machine",
        fields: ['event = "busy"', 'boot = "selected"'],
      },
      {
        name: "ambiguous-pool",
        negative: true,
        workers: 1,
        invariant: "Machine",
        fields: ['event = "ambiguousPool"', 'boot = "selected"'],
      },
      {
        name: "failed-recovery",
        negative: true,
        workers: 1,
        invariant: "Machine",
        fields: ['event = "failedRecovery"', 'boot = "selected"'],
      },
      {
        name: "invalid-boot",
        negative: true,
        workers: 1,
        invariant: "BootSettings",
        fields: ['event = "invalidBoot"', 'phase = "stop"', 'mode = "restart"'],
      },
      {
        name: "changed-policy",
        negative: true,
        workers: 1,
        invariant: "Machine",
        fields: ['event = "changedPolicy"', 'boot = "selected"'],
      },
      {
        name: "unresolved",
        negative: true,
        workers: 1,
        invariant: "Immutable",
        fields: ['event = "unresolved"', "intent = TRUE"],
      },
      {
        name: "wrong-platform",
        negative: true,
        workers: 1,
        invariant: "Immutable",
        fields: ['event = "wrongPlatform"', "intent = TRUE"],
      },
      {
        name: "changed-pin",
        negative: true,
        workers: 1,
        invariant: "Immutable",
        fields: ['event = "changedPin"', "intent = TRUE"],
      },
      {
        name: "changed-input",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "changedInput"', "sends = 1"],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ['event = "cancel"', "sends = 1"],
      },
      {
        name: "lost-reply",
        negative: true,
        workers: 1,
        invariant: "Observed",
        fields: ['event = "lostReply"', 'phase = "publish"'],
      },
      {
        name: "stale-ready",
        negative: true,
        workers: 1,
        invariant: "Observed",
        fields: ['event = "staleReady"', 'phase = "publish"'],
      },
      {
        name: "missing-goal",
        negative: true,
        workers: 1,
        invariant: "Observed",
        fields: ['event = "missingGoal"', 'phase = "publish"'],
      },
      {
        name: "dead-child",
        negative: true,
        workers: 1,
        invariant: "Observed",
        fields: ['event = "deadChild"', 'phase = "publish"'],
      },
      {
        name: "record",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ["endpoint = FALSE", 'phase = "confirm"'],
      },
      {
        name: "ack",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['report = "started"', 'event = "lostAck"'],
      },
      {
        name: "missing-journal",
        negative: true,
        workers: 1,
        invariant: "Removal",
        fields: ['event = "missingJournal"', "retired = TRUE"],
      },
      {
        name: "replaced",
        negative: true,
        workers: 1,
        invariant: "Removal",
        fields: ['event = "replaced"', "retired = TRUE"],
      },
      {
        name: "owner-identity",
        negative: true,
        workers: 1,
        invariant: "Recovery",
        fields: ['event = "ownerLost"', "admission = FALSE"],
      },
      {
        name: "stop-authority",
        negative: true,
        workers: 1,
        invariant: "StopAuthority",
        fields: ['event = "stopReplaced"', "signaled = TRUE"],
      },
      {
        name: "ready-buffered",
        negative: true,
        workers: 1,
        invariant: "Framed",
        fields: ['event = "readyBuffered"', "retired = FALSE"],
      },
      {
        name: "ready-partial",
        negative: true,
        workers: 1,
        invariant: "Framed",
        fields: ['event = "readyPartial"', "retired = FALSE"],
      },
      {
        name: "transfer",
        negative: true,
        workers: 1,
        invariant: "NoTransfer",
        fields: ['phase = "transfer"', 'report = "failed"'],
      },
    ],
  },
  {
    name: "cli-authored-start",
    module: "CliAuthoredStart",
    states: 991,
    negativeWorkers: 1,
    invariant: "Transfer",
    fields: ['answer = "transfer"', 'timing = "created"'],
    additionalControls: [
      {
        name: "setup",
        negative: true,
        workers: 1,
        invariant: "Order",
        fields: ['input = "setup"', 'phase = "chosen"'],
      },
      {
        name: "targeted",
        negative: true,
        workers: 1,
        invariant: "Order",
        fields: ['input = "targeted"', 'phase = "chosen"'],
      },
      {
        name: "budget",
        negative: true,
        workers: 1,
        invariant: "Order",
        fields: ['input = "budget"', 'phase = "chosen"'],
      },
      {
        name: "cap",
        negative: true,
        workers: 1,
        invariant: "Launch",
        fields: ['limit = "long"', 'answer = "transfer"'],
      },
      {
        name: "override",
        negative: true,
        workers: 1,
        invariant: "Launch",
        fields: ['limit = "override"', 'answer = "cap"'],
      },
      {
        name: "unknown",
        negative: true,
        workers: 1,
        invariant: "Verified",
        fields: ['input = "unknown"', 'answer = "ready"'],
      },
      {
        name: "repeat",
        negative: true,
        workers: 1,
        invariant: "Repeat",
        fields: ['input = "ready"', 'answer = "cap"'],
      },
      {
        name: "unsafe",
        negative: true,
        workers: 1,
        invariant: "Safe",
        fields: ['store = "unsafe"', "owned = TRUE"],
      },
      {
        name: "overwrite",
        negative: true,
        workers: 1,
        invariant: "Exclusive",
        fields: ['trace = "exists"', 'timing = "created"'],
      },
      {
        name: "refusal",
        negative: true,
        workers: 1,
        invariant: "Eligible",
        fields: ['store = "pinned"', "remove = TRUE"],
      },
      {
        name: "home",
        negative: true,
        workers: 1,
        invariant: "Eligible",
        fields: ['store = "no-home"', "remove = TRUE"],
      },
      {
        name: "swapped",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "swapped"', "remove = TRUE"],
      },
      {
        name: "marker",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "marker"', "remove = TRUE"],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "cancel"', "remove = TRUE"],
      },
      {
        name: "child",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "child"', "remove = TRUE"],
      },
      {
        name: "output",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "output"', "remove = TRUE"],
      },
      {
        name: "new-run",
        negative: true,
        workers: 1,
        invariant: "Checked",
        fields: ['event = "new-run"', "remove = TRUE"],
      },
      {
        name: "skip",
        negative: true,
        workers: 1,
        invariant: "Retired",
        fields: ['event = "same"', "remove = FALSE", 'phase = "done"'],
      },
      {
        name: "false-empty",
        negative: true,
        workers: 1,
        invariant: "Empty",
        fields: ['event = "new-run"', 'result = "complete"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Transfer",
        fields: ["owned = TRUE", 'result = "transfer"'],
      },
    ],
  },
  {
    name: "cli-authored-routes",
    module: "CliAuthoredRoutes",
    states: 140,
    negativeWorkers: 1,
    invariant: "Authority",
    fields: ['phase = "held"'],
    additionalControls: [
      {
        name: "rollback",
        negative: true,
        workers: 1,
        invariant: "Rollback",
        fields: ['phase = "refused"', 'event = "drift"'],
      },
      {
        name: "labels",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['projection = "advertised"', 'op = "run"'],
      },
      {
        name: "unarmed",
        negative: true,
        workers: 1,
        invariant: "Fence",
        fields: ["armed = FALSE", 'phase = "sent"'],
      },
      {
        name: "trust-exit",
        negative: true,
        workers: 1,
        invariant: "Ready",
        fields: ['phase = "ready"', "targets = FALSE"],
      },
      {
        name: "forget",
        negative: true,
        workers: 1,
        invariant: "Pending",
        fields: ['phase = "uncertain"', "claims = {}"],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["calls = 2", 'phase = "uncertain"'],
      },
      {
        name: "oneoff",
        negative: true,
        workers: 1,
        invariant: "Original",
        fields: ['op = "run"', 'phase = "stopping"'],
      },
      {
        name: "release",
        negative: true,
        workers: 1,
        invariant: "Retire",
        fields: ['phase = "stopped"', "absent = FALSE"],
      },
      {
        name: "drop-early",
        negative: true,
        workers: 1,
        invariant: "Preserve",
        fields: ['phase = "retained"', "claims = {}"],
      },
      {
        name: "recover-run",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['phase = "stopping"', "calls = 2"],
      },
    ],
  },
  {
    name: "cli-compose-aliases",
    module: "CliComposeAliases",
    states: 844,
    negativeWorkers: 1,
    invariant: "ReadScope",
    fields: ['root = "disabled"', "consulted = TRUE"],
    additionalControls: [
      {
        name: "setread",
        negative: true,
        workers: 1,
        invariant: "ReadScope",
        fields: ['op = "set"', "consulted = TRUE"],
      },
      {
        name: "local",
        negative: true,
        workers: 1,
        invariant: "Readable",
        fields: ['local = "bad"', 'phase = "resolve"'],
      },
      {
        name: "primary",
        negative: true,
        workers: 1,
        invariant: "Readable",
        fields: ['root = "bad"', 'phase = "resolve"'],
      },
      {
        name: "list",
        negative: true,
        workers: 1,
        invariant: "Resolution",
        fields: ['winner = "static"', "configured = TRUE"],
      },
      {
        name: "precedence",
        negative: true,
        workers: 1,
        invariant: "Resolution",
        fields: ['winner = "primary"', "configured = TRUE"],
      },
      {
        name: "override",
        negative: true,
        workers: 1,
        invariant: "Resolution",
        fields: ['local = "local"', 'phase = "ready"'],
      },
      {
        name: "revive",
        negative: true,
        workers: 1,
        invariant: "Resolution",
        fields: ['local = "hidden"', 'phase = "ready"'],
      },
      {
        name: "route",
        negative: true,
        workers: 1,
        invariant: "Resolution",
        fields: ['local = "hidden"', 'op = "run"', 'winner = "none"'],
      },
      {
        name: "missing",
        negative: true,
        workers: 1,
        invariant: "NoMissingWrite",
        fields: ['op = "unset"', "owned = TRUE", 'winner = "none"'],
      },
      {
        name: "parent",
        negative: true,
        workers: 1,
        invariant: "LocalOnly",
        fields: ['op = "unset"', "parentWrite = TRUE"],
      },
      {
        name: "delete",
        negative: true,
        workers: 1,
        invariant: "Edit",
        fields: ['op = "unset"', 'written = "absent"'],
      },
      {
        name: "hide",
        negative: true,
        workers: 1,
        invariant: "Edit",
        fields: ['op = "unset"', 'written = "hidden"'],
      },
      {
        name: "changed",
        negative: true,
        workers: 1,
        invariant: "Recheck",
        fields: ['event = "changed"', 'result = "ok"'],
      },
      {
        name: "cancelled",
        negative: true,
        workers: 1,
        invariant: "Recheck",
        fields: ['event = "cancelled"', 'result = "ok"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ["owned = TRUE", 'result = "transfer"'],
      },
    ],
  },
  {
    name: "cli-compose-ingress",
    module: "CliComposeIngress",
    states: 400,
    negativeWorkers: 1,
    invariant: "Trusted",
    fields: ["hit = TRUE", 'source = "engine"'],
    additionalControls: [
      {
        name: "generation",
        negative: true,
        workers: 1,
        invariant: "Trusted",
        fields: ["hit = TRUE", 'source = "generation"'],
      },
      {
        name: "unsettled",
        negative: true,
        workers: 1,
        invariant: "Trusted",
        fields: ["hit = TRUE", 'source = "unsettled"'],
      },
      {
        name: "invalid",
        negative: true,
        workers: 1,
        invariant: "Trusted",
        fields: ["hit = TRUE", 'source = "invalid"'],
      },
      {
        name: "overwrite",
        negative: true,
        workers: 1,
        invariant: "Protected",
        fields: ["current = FALSE"],
      },
      {
        name: "forget",
        negative: true,
        workers: 1,
        invariant: "Proof",
        fields: ['evidence = "transport"', 'record = "absent"'],
      },
      {
        name: "partial",
        negative: true,
        workers: 1,
        invariant: "Proof",
        fields: ['evidence = "partial"', 'record = "written"'],
      },
      {
        name: "retain",
        negative: true,
        workers: 1,
        invariant: "Proof",
        fields: ['evidence = "gone"', 'record = "original"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ['result = "transfer"', "probes = 1"],
      },
      {
        name: "unused",
        negative: true,
        workers: 1,
        invariant: "Plan",
        fields: ['phase = "ready"', 'override = "fresh"'],
      },
      {
        name: "drift",
        negative: true,
        workers: 1,
        invariant: "Recheck",
        fields: ['phase = "returned"', "current = FALSE"],
      },
      {
        name: "again",
        negative: true,
        workers: 1,
        invariant: "OneRead",
        fields: ["probes = 2", 'child = "failed"'],
      },
      {
        name: "success",
        negative: true,
        workers: 1,
        invariant: "OnlyFailure",
        fields: ['phase = "read"', 'child = "ok"'],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["starts = 2", "refreshed = TRUE"],
      },
      {
        name: "mask",
        negative: true,
        workers: 1,
        invariant: "Status",
        fields: ['child = "failed"', 'result = "ok"'],
      },
      {
        name: "winner",
        negative: true,
        workers: 1,
        invariant: "Winner",
        fields: ["current = FALSE", "refreshed = TRUE"],
      },
      {
        name: "skip",
        negative: true,
        workers: 1,
        invariant: "NextUse",
        fields: ["current = TRUE", "refreshed = FALSE", 'child = "failed"'],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "Cancelled",
        fields: ['result = "cancel"', "starts = 1"],
      },
    ],
  },
  {
    name: "cli-compose-internal",
    module: "CliComposeInternal",
    states: 626,
    negativeWorkers: 1,
    invariant: "Supported",
    fields: ["owner = TRUE", 'phase = "render"'],
    additionalControls: [
      {
        name: "network",
        negative: true,
        workers: 1,
        invariant: "Network",
        fields: ["dns = TRUE", "ingress = FALSE"],
      },
      {
        name: "share",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['hosts = "base"', 'copy = "branch"'],
      },
      {
        name: "mount",
        negative: true,
        workers: 1,
        invariant: "ReadOnly",
        fields: ['mounts = "writable"'],
      },
      {
        name: "roots",
        negative: true,
        workers: 1,
        invariant: "PublicRoots",
        fields: ['trust = "cert"', "replaceRoots = TRUE"],
      },
      {
        name: "overwrite",
        negative: true,
        workers: 1,
        invariant: "Held",
        fields: ["current = FALSE", 'phase = "probe"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Exclusive",
        fields: ['result = "transfer"', "owner = TRUE"],
      },
      {
        name: "omit",
        negative: true,
        workers: 1,
        invariant: "Stored",
        fields: ['phase = "probe"', 'file = "none"'],
      },
      {
        name: "wrong",
        negative: true,
        workers: 1,
        invariant: "Stored",
        fields: ['file = "base"', 'copy = "branch"'],
      },
      {
        name: "drift",
        negative: true,
        workers: 1,
        invariant: "Rechecked",
        fields: ["current = FALSE", "starts = 1"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["starts = 2", 'result = "failure"'],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "Cancelled",
        fields: ['result = "signal"', "starts = 1"],
      },
    ],
  },
  {
    name: "cli-external-delivery",
    module: "CliExternalDelivery",
    states: 186,
    negativeWorkers: 1,
    invariant: "Owned",
    fields: ["again = TRUE", 'stage = "done"'],
    additionalControls: [
      {
        name: "hidden",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'plan = "override"'],
      },
      {
        name: "bad",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'plan = "unknown"'],
      },
      {
        name: "repo",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'plan = "sibling"'],
      },
      {
        name: "control",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'plan = "control"'],
      },
      {
        name: "injected",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'plan = "injection"'],
      },
      {
        name: "inspect",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["calls = 1", 'action = "inspect"'],
      },
      {
        name: "repeated",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["calls = 3"],
      },
      {
        name: "incomplete",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['event = "denied"', "approved = TRUE"],
      },
      {
        name: "layers",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ['event = "layers"', 'stage = "done"'],
      },
      {
        name: "key",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ['event = "key"', 'stage = "done"'],
      },
      {
        name: "model",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ['event = "model"', 'stage = "done"'],
      },
      {
        name: "hook",
        negative: true,
        workers: 1,
        invariant: "Bound",
        fields: ['event = "hook"', 'stage = "done"'],
      },
      {
        name: "original",
        negative: true,
        workers: 1,
        invariant: "Isolated",
        fields: ['output = "original"'],
      },
      {
        name: "at-rest",
        negative: true,
        workers: 1,
        invariant: "Private",
        fields: ['stored = "value"'],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['event = "cancel"', 'stage = "done"'],
      },
      {
        name: "lost",
        negative: true,
        workers: 1,
        invariant: "Progress",
        fields: ['stage = "done"', 'output = "empty"'],
      },
    ],
  },
  {
    name: "cli-compose-run",
    module: "CliComposeRun",
    states: 1256,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['request = "unsupported"', "effect = TRUE"],
    additionalControls: [
      {
        name: "partial",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['file = "failed"', 'phase = "probe"'],
      },
      {
        name: "fallback",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['file = "failed"', 'result = "transfer"'],
      },
      {
        name: "omit",
        negative: true,
        workers: 1,
        invariant: "ProbeScope",
        fields: [
          'request = "ordinary"',
          'phase = "dispatch"',
          'probe = "none"',
        ],
      },
      {
        name: "mismatch",
        negative: true,
        workers: 1,
        invariant: "ProbeScope",
        fields: ['request = "mismatch"', 'phase = "dispatch"'],
      },
      {
        name: "drift",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ["current = FALSE", "starts = 1"],
      },
      {
        name: "drift-replay",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ["current = FALSE", 'result = "transfer"'],
      },
      {
        name: "failed",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "failed"', "skip = TRUE"],
      },
      {
        name: "other",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "other"', "skip = TRUE"],
      },
      {
        name: "stopped",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "stopped"', "skip = TRUE"],
      },
      {
        name: "array",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "array"', "skip = TRUE"],
      },
      {
        name: "empty",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "empty"', "skip = TRUE"],
      },
      {
        name: "force",
        negative: true,
        workers: 1,
        invariant: "Dependencies",
        fields: ['probe = "running"', "skip = FALSE", "starts = 1"],
      },
      {
        name: "abort-on-probe-failure",
        negative: true,
        workers: 1,
        invariant: "Progress",
        fields: [
          'probe = "failed"',
          "current = TRUE",
          "starts = 0",
          'result = "error"',
        ],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["starts = 2", 'result = "failure"'],
      },
      {
        name: "interrupt",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ["effect = TRUE", 'result = "transfer"'],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "Cancellation",
        fields: ['cancelled = "dispatch"', "starts = 1"],
      },
      {
        name: "before",
        negative: true,
        workers: 1,
        invariant: "Ordered",
        fields: ['phase = "acquire"', 'file = "none"'],
      },
      {
        name: "bypass",
        negative: true,
        workers: 1,
        invariant: "Delivery",
        fields: ['phase = "probe"', 'refs = "none"', "managed = TRUE"],
      },
      {
        name: "busy-replay",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['lock = "other"', 'result = "transfer"'],
      },
      {
        name: "unlink",
        negative: true,
        workers: 1,
        invariant: "Preserve",
        fields: ["foreign = TRUE", 'lock = "released"'],
      },
      {
        name: "stale-write",
        negative: true,
        workers: 1,
        invariant: "Preserve",
        fields: ["foreign = TRUE", 'refs = "ready"'],
      },
      {
        name: "retain",
        negative: true,
        workers: 1,
        invariant: "Released",
        fields: ['lock = "held"', 'phase = "probe"'],
      },
      {
        name: "literal",
        negative: true,
        workers: 1,
        invariant: "ValueFree",
        fields: ['refs = "literal"'],
      },
      {
        name: "ignore",
        negative: true,
        workers: 1,
        invariant: "Delivery",
        fields: ['refs = "failed"', 'phase = "probe"'],
      },
      {
        name: "tracked",
        negative: true,
        workers: 1,
        invariant: "LocalOnly",
        fields: ['usage = "registry"'],
      },
      {
        name: "channel",
        negative: true,
        workers: 1,
        invariant: "Channel",
        fields: ['copy = "linked"', 'notice = "stdout"'],
      },
      {
        name: "usage-replay",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['usage = "warning"', 'result = "transfer"'],
      },
      {
        name: "retarget",
        negative: true,
        workers: 1,
        invariant: "Revalidated",
        fields: ["current = FALSE", 'phase = "routes"'],
      },
      {
        name: "shared",
        negative: true,
        workers: 1,
        invariant: "Qualified",
        fields: ['routes = "base"', 'phase = "publish"'],
      },
      {
        name: "labels",
        negative: true,
        workers: 1,
        invariant: "Qualified",
        fields: ['routes = "failed"', 'phase = "publish"'],
      },
    ],
  },
  {
    name: "cli-compose-ownership",
    module: "CliComposeOwnership",
    states: 115,
    negativeWorkers: 1,
    invariant: "Exact",
    fields: ['key = "stale"', 'phase = "verify"'],
    additionalControls: [
      {
        name: "first",
        negative: true,
        workers: 1,
        invariant: "Engine",
        fields: ['first = "refused"', 'phase = "list"'],
      },
      {
        name: "skip",
        negative: true,
        workers: 1,
        invariant: "Engine",
        fields: [
          'op = "logs"',
          'listing = "failed"',
          'last = "none"',
          'phase = "decide"',
        ],
      },
      {
        name: "last",
        negative: true,
        workers: 1,
        invariant: "Engine",
        fields: ['op = "logs"', 'last = "refused"', 'phase = "decide"'],
      },
      {
        name: "foreign",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['listing = "foreign"', 'phase = "recheck"'],
      },
      {
        name: "mixed",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['listing = "mixed"', 'phase = "recheck"'],
      },
      {
        name: "unknown",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['listing = "unknown"', 'phase = "recheck"'],
      },
      {
        name: "invalid",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['listing = "invalid"', 'phase = "recheck"'],
      },
      {
        name: "failed",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['listing = "failed"', 'phase = "recheck"'],
      },
      {
        name: "other",
        negative: true,
        workers: 1,
        invariant: "Scope",
        fields: ['listing = "other"', "current = TRUE", 'result = "refused"'],
      },
      {
        name: "oneoff",
        negative: true,
        workers: 1,
        invariant: "Scope",
        fields: ['listing = "oneOff"', "current = TRUE", 'result = "refused"'],
      },
      {
        name: "empty",
        negative: true,
        workers: 1,
        invariant: "Scope",
        fields: ['listing = "empty"', "current = TRUE", 'result = "refused"'],
      },
      {
        name: "change",
        negative: true,
        workers: 1,
        invariant: "Fresh",
        fields: ["current = FALSE", 'result = "dispatch"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ['first = "ok"', 'result = "transfer"'],
      },
      {
        name: "signal",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ['first = "ok"', 'listing = "none"', 'result = "transfer"'],
      },
    ],
  },
  {
    name: "cli-compose-companion",
    module: "CliComposeCompanion",
    states: 384,
    negativeWorkers: 1,
    invariant: "Selection",
    fields: ['source = "unsafe"', 'phase = "read"'],
    additionalControls: [
      {
        name: "changed",
        negative: true,
        workers: 1,
        invariant: "Selection",
        fields: ['source = "changed"', 'phase = "read"'],
      },
      {
        name: "omit",
        negative: true,
        workers: 1,
        invariant: "Selection",
        fields: ['request = "mixed"', 'docker = "off"'],
      },
      {
        name: "persistent",
        negative: true,
        workers: 1,
        invariant: "Selection",
        fields: ['request = "persistent"', 'docker = "running"'],
      },
      {
        name: "unknown",
        negative: true,
        workers: 1,
        invariant: "Selection",
        fields: ['request = "unknown"', "follow = TRUE", 'docker = "running"'],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "Selection",
        fields: ['source = "absent"', "follow = TRUE", 'cursor = "off"'],
      },
      {
        name: "splice",
        negative: true,
        workers: 1,
        invariant: "CleanStart",
        fields: ['generation = "next"', 'pending = "first"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ['generation = "unsafe"', 'result = "transfer"'],
      },
      {
        name: "detach",
        negative: true,
        workers: 1,
        invariant: "StayAttached",
        fields: ["follow = TRUE", 'cursor = "drained"'],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "NoReplay",
        fields: ["follow = TRUE", 'cursor = "waiting"', 'result = "transfer"'],
      },
      {
        name: "docker",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['docker = "running"', 'result = "end"'],
      },
      {
        name: "drain",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ["follow = FALSE", 'cursor = "open"', 'result = "end"'],
      },
      {
        name: "idle",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: [
          "follow = TRUE",
          'cursor = "waiting"',
          'docker = "off"',
          'result = "end"',
        ],
      },
    ],
  },
  {
    name: "cli-compose-logs",
    module: "CliComposeLogs",
    states: 184,
    negativeWorkers: 1,
    invariant: "Ownership",
    fields: ['mode = "other"', 'phase = "launch"'],
    additionalControls: [
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Ownership",
        fields: ['result = "transfer"'],
      },
      {
        name: "extend",
        negative: true,
        workers: 1,
        invariant: "Deadline",
        fields: ['grace = "restarted"'],
      },
      {
        name: "timeout",
        negative: true,
        workers: 1,
        invariant: "Interrupted",
        fields: ['result = "incomplete"', 'ending = "eof"'],
      },
      {
        name: "signal",
        negative: true,
        workers: 1,
        invariant: "Interrupted",
        fields: ['result = "signal"', 'ending = "eof"'],
      },
      {
        name: "closed-reader",
        negative: true,
        workers: 1,
        invariant: "Interrupted",
        fields: ['result = "closed-reader"', 'ending = "eof"'],
      },
      {
        name: "no-exit",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['status = "running"', 'ending = "exit:N"'],
      },
      {
        name: "no-stdout",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['closed = {"stderr"}'],
      },
      {
        name: "no-stderr",
        negative: true,
        workers: 1,
        invariant: "Complete",
        fields: ['closed = {"stdout"}'],
      },
      {
        name: "forced",
        negative: true,
        workers: 1,
        invariant: "Fallback",
        fields: ['mode = "forced"', 'result = "disabled"'],
      },
      {
        name: "zero",
        negative: true,
        workers: 1,
        invariant: "Fallback",
        fields: ['status = "zero"', 'result = "disabled"'],
      },
      {
        name: "no-diagnostic",
        negative: true,
        workers: 1,
        invariant: "Fallback",
        fields: ["diagnostic = FALSE", 'result = "disabled"'],
      },
      {
        name: "ignore",
        negative: true,
        workers: 1,
        invariant: "Fallback",
        fields: [
          "diagnostic = TRUE",
          'mode = "implicit"',
          'status = "nonzero"',
          'result = "child"',
        ],
      },
      {
        name: "wrong-code",
        negative: true,
        workers: 1,
        invariant: "ExitCode",
        fields: ['status = "nonzero"', 'ending = "eof"'],
      },
    ],
  },
  {
    name: "cli-compose-exec",
    module: "CliComposeExec",
    states: 299,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['phase = "attempt"', 'admission = "stale"', "warned = FALSE"],
    additionalControls: [
      {
        name: "base",
        negative: true,
        workers: 1,
        invariant: "Usage",
        fields: ['copy = "base"', "updated = TRUE"],
      },
      {
        name: "early",
        negative: true,
        workers: 1,
        invariant: "Usage",
        fields: ['selection = "unsupported"', "updated = TRUE"],
      },
      {
        name: "skip-usage",
        negative: true,
        workers: 1,
        invariant: "Usage",
        fields: ['copy = "branch"', "updated = FALSE"],
      },
      {
        name: "replay-usage",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["updated = TRUE", "fresh = FALSE", 'result = "compat"'],
      },
      {
        name: "after-usage",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["updated = TRUE", "warned = FALSE", 'admission = "stale"'],
      },
      {
        name: "overlay",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['selection = "mismatch"', 'phase = "attempt"'],
      },
      {
        name: "cancel",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["pending = TRUE", 'admission = "cancelled"'],
      },
      {
        name: "after-warning",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ["warned = TRUE", 'admission = "stale"'],
      },
      {
        name: "warning",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ["warned = TRUE", 'result = "compat"', "fresh = FALSE"],
      },
      {
        name: "retry",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['outcome = "failed-spawn"', 'result = "compat"'],
      },
      {
        name: "wrong-exit",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['outcome = "other"', 'probe = "current"'],
      },
      {
        name: "old-project",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['outcome = "one"', 'probe = "stale"'],
      },
      {
        name: "replacement",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ["fresh = FALSE", 'probe = "current"', 'result = "hint"'],
      },
      {
        name: "incomplete",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['evidence = "unknown"', 'result = "hint"'],
      },
      {
        name: "running",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['evidence = "running"', 'result = "hint"'],
      },
      {
        name: "ignore",
        negative: true,
        workers: 1,
        invariant: "Interrupted",
        fields: ["pending = TRUE", 'phase = "done"', 'result = "child"'],
      },
      {
        name: "changed-exit",
        negative: true,
        workers: 1,
        invariant: "Preserved",
        fields: ["pending = FALSE", 'outcome = "other"', 'result = "error"'],
      },
    ],
  },
  {
    name: "cli-host",
    module: "CliHost",
    states: 371,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['phase = "active"', "fresh = FALSE", "launched = TRUE"],
    additionalControls: [
      {
        name: "handoff",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['phase = "compat"', "launched = TRUE", 'child = "reaped"'],
      },
      {
        name: "caller",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['target = "caller"', 'phase = "active"', 'child = "live"'],
      },
      {
        name: "saved-pid",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['target = "saved"', 'phase = "read"', 'receipt = "running"'],
      },
      {
        name: "reaped",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['target = "late"', 'child = "reaped"', 'phase = "active"'],
      },
      {
        name: "no-sweep",
        negative: true,
        workers: 1,
        invariant: "Cleaned",
        fields: ['child = "reaped"', 'cancel = "signal"', "swept = FALSE"],
      },
      {
        name: "leader",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['target = "pid"', "swept = TRUE", 'child = "live"'],
      },
      {
        name: "storage",
        negative: true,
        workers: 1,
        invariant: "Preserved",
        fields: ['receipt = "failed"', 'result = "error"', 'child = "reaped"'],
      },
      {
        name: "timeout",
        negative: true,
        workers: 1,
        invariant: "Preserved",
        fields: ['cancel = "timeout"', 'result = "child"', "swept = TRUE"],
      },
      {
        name: "incomplete",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'observation = "unknown"',
          'current = "same"',
          'retired = "interrupted"',
        ],
      },
      {
        name: "replacement",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'observation = "gone"',
          'current = "newer"',
          'retired = "interrupted"',
        ],
      },
      {
        name: "expire-running",
        negative: true,
        workers: 1,
        invariant: "Retained",
        fields: [
          'phase = "expired"',
          'receipt = "running"',
          'retired = "none"',
        ],
      },
    ],
  },
  {
    name: "cli-host-terminal",
    module: "CliHostTerminal",
    states: 393,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['phase = "active"', "ready = FALSE", 'child = "live"'],
    additionalControls: [
      {
        name: "stale",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "active"', "fresh = FALSE", "ready = TRUE"],
      },
      {
        name: "stopped",
        negative: true,
        workers: 1,
        invariant: "NotStopped",
        fields: ['phase = "closing"', 'child = "stopped"', "ack = FALSE"],
      },
      {
        name: "suspend",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ['phase = "suspended"', 'owner = "shell"', 'mode = "program"'],
      },
      {
        name: "resume",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ['phase = "active"', 'owner = "job"', 'mode = "shell"'],
      },
      {
        name: "seize",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ['phase = "released"', 'owner = "shell"', 'mode = "other"'],
      },
      {
        name: "no-restore",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: [
          'phase = "released"',
          'owner = "shell"',
          'mode = "program"',
          'cause = "signal"',
        ],
      },
      {
        name: "drop-key",
        negative: true,
        workers: 1,
        invariant: "Delivered",
        fields: ["key = TRUE", "pending = FALSE", 'result = "program"'],
      },
      {
        name: "caller",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['phase = "swept"', 'target = "caller"', 'child = "live"'],
      },
      {
        name: "late",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['phase = "finished"', 'target = "reused"', 'cause = "signal"'],
      },
      {
        name: "abandon",
        negative: true,
        workers: 1,
        invariant: "Cleaned",
        fields: ['phase = "swept"', 'target = "none"', 'cause = "wrapper"'],
      },
      {
        name: "no-direct",
        negative: true,
        workers: 1,
        invariant: "Cleaned",
        fields: [
          'phase = "swept"',
          'target = "group"',
          'child = "live"',
          "detached = TRUE",
          "direct = FALSE",
        ],
      },
      {
        name: "no-ack",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'result = "program"',
          "ack = FALSE",
          "eof = TRUE",
          "ended = TRUE",
        ],
      },
      {
        name: "no-eof",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'result = "program"',
          "ack = TRUE",
          "eof = FALSE",
          "ended = TRUE",
        ],
      },
      {
        name: "no-exit",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'result = "program"',
          "ack = TRUE",
          "eof = TRUE",
          "ended = FALSE",
        ],
      },
      {
        name: "lost",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['result = "program"', 'cause = "leader"', 'target = "group"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['phase = "finished"', 'result = "compat"', 'target = "group"'],
      },
    ],
  },
  {
    name: "cli-terminal",
    module: "CliTerminal",
    states: 651,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['phase = "live"', "fresh = FALSE", "launched = TRUE"],
    additionalControls: [
      {
        name: "background",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "live"', "foreground = FALSE", "launched = TRUE"],
      },
      {
        name: "cancel-before",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "live"', 'signal = "before"', "launched = TRUE"],
      },
      {
        name: "shared-group",
        negative: true,
        workers: 1,
        invariant: "Scoped",
        fields: ['phase = "live"', 'target = "group"', "reaped = FALSE"],
      },
      {
        name: "early-restore",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ['phase = "restored"', "reaped = FALSE", "eof = TRUE"],
      },
      {
        name: "skip-restore",
        negative: true,
        workers: 1,
        invariant: "Restored",
        fields: ['phase = "restored"', "reaped = TRUE", 'restore = "pending"'],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "Once",
        fields: ['phase = "declined"', "launched = TRUE", 'reply = "missing"'],
      },
      {
        name: "lost",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['result = "success"', 'reply = "missing"', 'probe = "empty"'],
      },
      {
        name: "foreign",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['result = "success"', 'reply = "foreign"', "eof = TRUE"],
      },
      {
        name: "unclosed",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['result = "success"', 'reply = "completed"', "eof = FALSE"],
      },
      {
        name: "other-session",
        negative: true,
        workers: 1,
        invariant: "Correlated",
        fields: ['phase = "observed"', 'probe = "other"', 'notice = "present"'],
      },
      {
        name: "retained",
        negative: true,
        workers: 1,
        invariant: "Preserved",
        fields: ['result = "failure"', 'reply = "retained"', 'restore = "ok"'],
      },
      {
        name: "restore-error",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: [
          'result = "success"',
          'reply = "completed"',
          'restore = "failed"',
        ],
      },
      {
        name: "cancel-after",
        negative: true,
        workers: 1,
        invariant: "Canceled",
        fields: ['phase = "done"', 'signal = "after"', 'result = "failure"'],
      },
    ],
  },
  {
    name: "cli-activity",
    module: "CliActivity",
    states: 129,
    negativeWorkers: 1,
    invariant: "OneHandler",
    fields: ['phase = "record"', "eligible = FALSE"],
    additionalControls: [
      {
        name: "change-exit",
        negative: true,
        workers: 1,
        invariant: "BestEffort",
        fields: ['phase = "dropped"', "result = 0", "returned = 1"],
      },
      {
        name: "repeat",
        negative: true,
        workers: 1,
        invariant: "AtMostOnce",
        fields: ['phase = "written"', "writes = {0, 1}", "current = 1"],
      },
      {
        name: "retired",
        negative: true,
        workers: 1,
        invariant: "Retained",
        fields: [
          'phase = "saved"',
          "opened = 0",
          "current = 2",
          "writes = {0}",
        ],
      },
      {
        name: "rotate-locked",
        negative: true,
        workers: 1,
        invariant: "Serialized",
        fields: ['phase = "open"', "locked = TRUE", "current = 1"],
      },
      {
        name: "unsafe",
        negative: true,
        workers: 1,
        invariant: "PrivateFile",
        fields: ['phase = "written"', "private = FALSE", "writes = {0}"],
      },
    ],
  },
  {
    // A distinct decision before dispatch and a separately observable
    // reply and record retirement after dispatch.
    name: "cli-stop",
    module: "CliStop",
    states: 53,
    negativeWorkers: 1,
    invariant: "Admitted",
    fields: ['phase = "sent"', 'store = "blocked"', "requests = 1"],
    additionalControls: [
      {
        name: "stale",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "sent"', "requests = 1", "fresh = FALSE"],
      },
      {
        name: "stopped-pool",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "sent"', "requests = 1", "healthy = FALSE"],
      },
      {
        name: "canceled",
        negative: true,
        workers: 1,
        invariant: "Admitted",
        fields: ['phase = "sent"', "requests = 1", "canceled = TRUE"],
      },
      {
        name: "replay",
        negative: true,
        workers: 1,
        invariant: "SingleOwner",
        fields: ['phase = "compat"', "requests = 1", "ack = FALSE"],
      },
      {
        name: "lost-reply",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['phase = "stopped"', "retired = TRUE", "ack = FALSE"],
      },
      {
        name: "retained",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['phase = "stopped"', "retired = FALSE", "ack = TRUE"],
      },
      {
        name: "changed-store",
        negative: true,
        workers: 1,
        invariant: "Confirmed",
        fields: ['phase = "stopped"', "retired = TRUE", "held = FALSE"],
      },
      {
        name: "false-empty",
        negative: true,
        workers: 1,
        invariant: "Empty",
        fields: ['phase = "nothing"', 'store = "empty"', "fresh = FALSE"],
      },
    ],
  },
  {
    // One dashboard intent, with independently closing output streams and
    // two distinct signal observations before the action is reaped.
    name: "cli-dashboard",
    module: "CliDashboard",
    states: 713,
    negativeWorkers: 1,
    invariant: "Authorized",
    fields: ["issued = 1", "verified = FALSE", "current = TRUE"],
    additionalControls: [
      {
        name: "direct-owner",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "replaced"'],
      },
      {
        name: "direct-skip",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "direct"'],
      },
      {
        name: "shell-selection",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", "current = FALSE", 'target = "refused-shell"'],
      },
      {
        name: "shell-change",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "refused-shell"'],
      },
      {
        name: "shell-raw",
        negative: true,
        workers: 1,
        invariant: "RestoredFirst",
        fields: ['phase = "handoff"', "restored = FALSE"],
      },
      {
        name: "shell-reader",
        negative: true,
        workers: 1,
        invariant: "RestoredFirst",
        fields: ['phase = "handoff"', "reader = TRUE"],
      },
      {
        name: "fresh-scope",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "wrong-action"'],
      },
      {
        name: "service-skip",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "checking"'],
      },
      {
        name: "service-change",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", 'target = "changed"'],
      },
      {
        name: "changed-root",
        negative: true,
        workers: 1,
        invariant: "Authorized",
        fields: ["issued = 1", "verified = TRUE", "current = FALSE"],
      },
      {
        name: "duplicate",
        negative: true,
        workers: 1,
        invariant: "Single",
        fields: ["issued = 2", 'leader = "running"'],
      },
      {
        name: "raw-drain",
        negative: true,
        workers: 1,
        invariant: "RestoredFirst",
        fields: ['phase = "drain"', "restored = FALSE", "issued = 1"],
      },
      {
        name: "left-reader",
        negative: true,
        workers: 1,
        invariant: "RestoredFirst",
        fields: ['phase = "drain"', "restored = TRUE", "reader = TRUE"],
      },
      {
        name: "abandon",
        negative: true,
        workers: 1,
        invariant: "Settled",
        fields: ['phase = "done"', 'leader = "running"', 'result = "pending"'],
      },
      {
        name: "lost-signal",
        negative: true,
        workers: 1,
        invariant: "Forwarded",
        fields: ['phase = "drain"', 'sampled = "term"', 'sent = "int"'],
      },
      {
        name: "stale-group",
        negative: true,
        workers: 1,
        invariant: "Owned",
        fields: ['phase = "drain"', 'result = "incomplete"', "late = TRUE"],
      },
      {
        name: "one-stream",
        negative: true,
        workers: 1,
        invariant: "BothStreams",
        fields: ['result = "ok"', 'pipes = {"err"}'],
        alternativeWitnesses: [
          ['result = "ok"', 'pipes = {"out"}'],
          ['result = "failed"', 'pipes = {"err"}'],
          ['result = "failed"', 'pipes = {"out"}'],
        ],
      },
      {
        name: "false-success",
        negative: true,
        workers: 1,
        invariant: "BothStreams",
        fields: ['result = "ok"', 'pipes = {"out", "err"}'],
      },
    ],
  },
  {
    // src/lib/process-exit.ts: the CLI never exits while held work runs or
    // before its output is flushed.
    name: "cli-process-exit",
    module: "ProcessExit",
    states: 298,
    invariant: "NoExitWithPendingHold",
    fields: ['phase = "flushing"', "snap = {}", "buffered = FALSE"],
    alternativeWitnesses: [
      ['phase = "flushing"', "snap = {}", "buffered = TRUE"],
    ],
    additionalControls: [
      {
        name: "no-end",
        negative: true,
        invariant: "NoLostOutput",
        fields: ['phase = "exited"', "buffered = TRUE"],
      },
    ],
  },
  {
    // src/lib/proxy-ingress-addresses.ts: a record `hack run` trusts names
    // the running address unless an outside change followed its read.
    name: "ingress-address-record",
    module: "IngressRecord",
    states: 922_875,
    invariant: "TrustedRecordIsCurrent",
    // Addresses and changers are symmetric, so a two-worker search may end
    // on either; the pinned fields are the ones every first witness shares.
    fields: ["gen = 1", "settled = FALSE", "extSinceWrite = FALSE"],
    additionalControls: [
      {
        name: "unsettled",
        negative: true,
      },
      {
        // Overlapping changes: one settles while the other still moves the
        // containers, and a read in between is trusted.
        name: "unlocked",
        negative: true,
        fields: ["gen = 3", "settled = TRUE", "extSinceWrite = FALSE"],
      },
    ],
  },
  {
    name: "dependency-auto-refresh",
    module: "AutoRefresh",
    states: 141,
    invariant: "NoReplayAfterUnconfirmed",
    fields: [...unconfirmedRefreshReplayFields, "attempts = 2"],
    // Earlier attempts may complete or refuse before an unconfirmed refresh.
    // The negative config allows up to five attempts.
    alternativeWitnesses: [3, 4, 5].map((attempts) => [
      ...unconfirmedRefreshReplayFields,
      `attempts = ${attempts}`,
    ]),
  },
  {
    name: "relay-lifecycle-barrier",
    module: "Barrier",
    states: 1590,
    invariant: "NoUnretiredTarget",
    fields: [
      "unsafeCommit = TRUE",
      'phase = "effect-started"',
      "journal = TRUE",
      "ownerAlive = TRUE",
      "connections = {1, 2}",
    ],
    alternativeWitnesses: [
      [
        "unsafeCommit = TRUE",
        'phase = "effect-started"',
        "journal = TRUE",
        "ownerAlive = TRUE",
        "connections = {2}",
      ],
      [
        "unsafeCommit = TRUE",
        'phase = "effect-started"',
        "journal = TRUE",
        "ownerAlive = TRUE",
        "connections = {1}",
      ],
    ],
  },
  {
    name: "relay-authorization",
    module: "Authorization",
    states: 7,
    invariant: "NoLateWrite",
    fields: ["active = FALSE", "lateWrite = TRUE", 'phase = "done"'],
  },
  {
    name: "mcp-startup-cancellation",
    module: "Cancellation",
    states: 10,
    invariant: "NoLatePublication",
    fields: ["cancelled = TRUE", "latePublication = TRUE"],
  },
  {
    name: "mcp-startup",
    module: "Startup",
    states: 27,
    invariant: "NoRevokedGrant",
    fields: ["granted = TRUE", "killed = TRUE"],
  },
  {
    name: "authority-snapshot",
    module: "Routing",
    states: 11,
    invariant: "NoWrongReservation",
    fields: ["observed = 1", "delivered = 2"],
  },
  {
    name: "authority-lifetime",
    module: "Lifetime",
    states: 9,
    invariant: "NoAuthorityAfterDown",
    fields: ["running = FALSE", "authority = TRUE"],
  },
  {
    name: "publication-journal",
    module: "Journal",
    states: 50,
    invariant: "Safe",
    fields: ["alive = TRUE", "recoveredLive = TRUE"],
  },
  {
    // HACK-2442: one batch of route/port bridges, its fences and its release;
    // see tests/models/tla/bridge-batch/COVERAGE.md.
    name: "bridge-batch",
    module: "BridgeBatch",
    states: 14_674,
    invariant: "Safe",
    fields: ['opc = "late"', 'relay = [r |-> "running", p |-> "running"]'],
    additionalControls: [
      {
        name: "child-fence",
        negative: true,
        fields: ["staleLaunch = TRUE", 'lease = "free"'],
      },
      {
        name: "release-order",
        negative: true,
        fields: ['rpc = "late"', 'lease = "cleanup"'],
      },
      {
        name: "ready-reachable",
        negative: true,
        invariant: "NeverReady",
        fields: ['opc = "ready"', 'cpc = [r |-> "done", p |-> "done"]'],
      },
      {
        name: "release-reachable",
        negative: true,
        invariant: "NeverReleased",
        fields: ['rpc = "done"', 'lease = "free"'],
      },
      {
        name: "release-after-ready",
        negative: true,
        invariant: "NeverReleasedAfterReady",
        fields: ['rpc = "done"', "everReady = TRUE"],
      },
      {
        name: "stale-stop-reachable",
        negative: true,
        invariant: "NeverStaleStop",
        fields: ['opc = "failed"', 'lease = "free"'],
      },
    ],
  },
  {
    name: "native-route-inventory-read",
    module: "RouteInventory",
    states: 1238,
    invariant: "Safe",
    fields: ['pc = "accepted"', 'since = {"c"}'],
    additionalControls: [
      {
        name: "refusal-reachable",
        negative: true,
        invariant: "NeverRefused",
        fields: ["attempt = 3", 'pc = "refused"'],
        workers: 1,
      },
      {
        name: "repeat-accepted-reachable",
        negative: true,
        invariant: "NeverAcceptedAfterRepeat",
        fields: ["repeated = TRUE", 'pc = "accepted"'],
        workers: 1,
      },
    ],
  },
  {
    // Which routing checks `hack up` and `hack restart` make for a routed
    // native-format project on the Compose backend, and the two that stand on
    // the routing check directly before them.
    name: "native-route-check-schedule",
    module: "RouteChecks",
    states: 168,
    invariant: "EffectsGuarded",
    fields: ['unguarded = {"armed"}', "storage = TRUE", "builds = FALSE"],
    additionalControls: [
      {
        name: "record-kept",
        negative: true,
        invariant: "EffectsGuarded",
        fields: ['unguarded = {"hook"}', "hooks = TRUE"],
        workers: 1,
      },
      {
        name: "guard-reuse-reachable",
        negative: true,
        invariant: "NeverReusesGuard",
        fields: ['reused = {"arm"}'],
        workers: 1,
      },
      {
        name: "transition-reuse-reachable",
        negative: true,
        invariant: "NeverReusesTransition",
        fields: ['reused = {"arm", "finalize"}'],
        workers: 1,
      },
    ],
  },
  {
    // One native-format run with one HTTP route on two hosts, the project
    // host and the OAuth alias host (HACK-2908, HACK-3048): the owner
    // publishes every host before it reports ready, and the run's cleanup
    // releases the publications, relay and slot before any container stops.
    // Another instance of the project (the base, or a branch instance,
    // HACK-3048) publishes its own hosts beside it, and the registry never
    // lets two graphs own one host; see tests/models/tla/README.md.
    name: "native-route-publication",
    module: "RoutePublication",
    states: 210,
    invariant: "NoReadyWithoutRoute",
    fields: ["unsafeReady = TRUE", "reported = TRUE"],
    additionalControls: [
      {
        // Ready after only one of the two hosts was observed.
        name: "one-host-ready",
        negative: true,
        invariant: "NoReadyWithoutRoute",
        fields: [
          "unsafeReady = TRUE",
          "reported = TRUE",
          'claim = [project |-> "observed", alias |-> "launched"]',
        ],
        alternativeWitnesses: [
          [
            "unsafeReady = TRUE",
            "reported = TRUE",
            'claim = [project |-> "launched", alias |-> "observed"]',
          ],
        ],
      },
      {
        name: "stop-before-release",
        negative: true,
        invariant: "NoStopBeforeRelease",
        fields: ['graph = "stopped"', 'cleanup = "stopped"'],
        workers: 1,
      },
      {
        name: "unbound-exit",
        negative: true,
        invariant: "NoUnboundExit",
        fields: [
          "earlyExit = TRUE",
          "proof = FALSE",
          'cleanup = "released"',
          'owner = "alive"',
        ],
        workers: 1,
      },
      {
        name: "retirement-reachable",
        negative: true,
        invariant: "NeverRetired",
        fields: [
          'graph = "stopped"',
          'slot = "free"',
          'claim = [project |-> "none", alias |-> "none"]',
          'child = "reaped"',
        ],
      },
      {
        // Without the registry's claim check, a branch instance on the base
        // instance's own hosts publishes them for both graphs.
        name: "shared-host",
        negative: true,
        invariant: "NoSharedHost",
        fields: ['other = "claimed"', 'child = "live"'],
      },
      {
        // A branch instance whose hosts are not qualified with its branch is
        // refused while the base holds them: never ready side by side.
        name: "unqualified-alone",
        negative: false,
        states: 155,
      },
      {
        // With branch-qualified hosts both instances are ready together.
        name: "side-by-side-reachable",
        negative: true,
        invariant: "NeverSideBySide",
        fields: ["reported = TRUE", 'other = "claimed"', 'cleanup = "idle"'],
      },
    ],
  },
  {
    // The frontend of one routed native-format run and its shared HTTPS lease
    // (HACK-2908): recorded before the request, held before ready, released
    // only after removal, records retired only after the release or a refused
    // one that keeps the record, which `hack down` then releases (HACK-2959);
    // see tests/models/tla/native-route-lease/COVERAGE.md. One lease serves
    // both hosts of the route, and ready waits for each (HACK-3048). Another
    // instance of the project holds its own lease beside it; records keyed by
    // instance keep every sweep to this instance's leases.
    name: "native-route-lease",
    module: "RouteLease",
    states: 470,
    invariant: "NoStrandedLease",
    fields: ['front = "dead"', "record = FALSE"],
    additionalControls: [
      {
        // Ready after only one of the two hosts answered through the lease.
        name: "one-host-answered",
        negative: true,
        invariant: "NoReadyWithoutLease",
        fields: [
          "unsafeReady = TRUE",
          "announced = TRUE",
          "answered = [project |-> TRUE, alias |-> FALSE]",
        ],
        alternativeWitnesses: [
          [
            "unsafeReady = TRUE",
            "announced = TRUE",
            "answered = [project |-> FALSE, alias |-> TRUE]",
          ],
        ],
      },
      {
        name: "ready-without-lease",
        negative: true,
        invariant: "NoReadyWithoutLease",
        fields: ["unsafeReady = TRUE", "announced = TRUE"],
      },
      {
        name: "release-before-removal",
        negative: true,
        invariant: "NoReleaseBeforeRemoval",
        fields: ['run = "ready"', 'lease = "released"'],
      },
      {
        name: "retire-over-lease",
        negative: true,
        invariant: "NoRetireOverLease",
        fields: ["retired = TRUE", "record = TRUE"],
      },
      {
        name: "settlement-reachable",
        negative: true,
        invariant: "NeverSettled",
        fields: ["retired = TRUE", 'lease = "released"', "record = FALSE"],
      },
      {
        // A refused `hack down` that dropped the record strands the lease.
        name: "refused-down-drops-record",
        negative: true,
        invariant: "NoStrandedLease",
        fields: ["retired = TRUE", "record = FALSE", "downRefused = 1"],
      },
      {
        // The retry is reached: a refused `hack down`, then one that settles.
        name: "down-retry-reachable",
        negative: true,
        invariant: "NeverDownRetry",
        fields: ['via = "down"', "record = FALSE", "downRefused = 1"],
        alternativeWitnesses: [
          ['via = "down"', "record = FALSE", "downRefused = 2"],
        ],
      },
      {
        // Lease records keyed by project, not by instance: a sweep of this
        // instance releases the other instance's lease while its run is up.
        name: "project-keyed-record",
        negative: true,
        invariant: "NoForeignRelease",
        fields: ["otherLost = TRUE", 'other = "none"'],
      },
      {
        // Both instances are ready together, each through its own lease.
        name: "side-by-side-reachable",
        negative: true,
        invariant: "NeverSideBySide",
        fields: ["announced = TRUE", 'lease = "held"', 'other = "held"'],
      },
    ],
  },
  {
    // One routed native-format run of a project with lifecycle hooks
    // (HACK-2947): no route after a failed up.before, the lease held before
    // up.after and released only after down.after, no down hook once the graph
    // owner was killed, and a frontend that then ends as a crash would, so
    // `hack down` still selects the run; see
    // tests/models/tla/native-route-hooks/COVERAGE.md.
    name: "native-route-hooks",
    module: "RouteHooks",
    states: 42,
    invariant: "NoStrandedRun",
    fields: ['front = "unwound"', 'graph = "lost"'],
    additionalControls: [
      {
        name: "publish-after-failed-hook",
        negative: true,
        invariant: "NoPublishAfterFailedHook",
        fields: ['upBefore = "failed"', 'graph = "ready"'],
      },
      {
        name: "up-after-without-lease",
        negative: true,
        invariant: "NoHookedReadyWithoutLease",
        fields: ["upAfter = TRUE", 'lease = "none"'],
      },
      {
        name: "release-before-down-after",
        negative: true,
        invariant: "NoReleaseBeforeDownAfter",
        fields: [
          'lease = "released"',
          "downBefore = TRUE",
          "downAfter = FALSE",
        ],
      },
      {
        name: "down-hook-after-owner-loss",
        negative: true,
        invariant: "NoDownHookAfterOwnerLoss",
        fields: ["ownerLost = TRUE", "downBefore = TRUE"],
      },
      {
        // An ordinary stop settles: both down hooks, then the release.
        name: "stop-reachable",
        negative: true,
        invariant: "NeverStopSettled",
        fields: ["retired = TRUE", 'via = "frontend"', "downAfter = TRUE"],
      },
      {
        // `hack down` after a lost frontend settles with both down hooks.
        name: "takeover-reachable",
        negative: true,
        invariant: "NeverTakeoverSettled",
        fields: ["retired = TRUE", 'via = "takeover"', "downAfter = TRUE"],
      },
      {
        // `hack down` after a killed graph owner settles with no down hook.
        name: "recovery-reachable",
        negative: true,
        invariant: "NeverRecoverySettled",
        fields: ["retired = TRUE", 'via = "recovery"', "downBefore = FALSE"],
      },
    ],
  },
  {
    // Bridge slots shared by two project runs in one running pool (U13): the
    // early free-slot check is advisory, reservation is all or none and takes
    // only free slots; see tests/models/tla/README.md.
    name: "bridge-slots",
    module: "BridgeSlots",
    states: 674,
    invariant: "Safe",
    fields: [
      'phase = [a |-> "running", b |-> "failed"]',
      "raced = [a |-> FALSE, b |-> FALSE]",
    ],
    alternativeWitnesses: [
      [
        'phase = [a |-> "failed", b |-> "running"]',
        "raced = [a |-> FALSE, b |-> FALSE]",
      ],
    ],
    additionalControls: [
      {
        name: "partial",
        negative: true,
        fields: [
          'phase = [a |-> "running", b |-> "failed"]',
          "raced = [a |-> FALSE, b |-> TRUE]",
        ],
        alternativeWitnesses: [
          [
            'phase = [a |-> "failed", b |-> "running"]',
            "raced = [a |-> TRUE, b |-> FALSE]",
          ],
        ],
      },
      {
        name: "trust-check",
        negative: true,
        fields: ["stolen = TRUE", 'phase = [a |-> "running", b |-> "running"]'],
      },
      {
        name: "both-running",
        negative: true,
        invariant: "NeverBothRunning",
        fields: [
          "stolen = FALSE",
          'phase = [a |-> "running", b |-> "running"]',
        ],
      },
    ],
  },
  {
    name: "per-service-publication",
    module: "PerServicePublication",
    states: 811,
    invariant: "Safe",
    fields: [
      'recorded = {"first"}',
      'child = [first |-> "gated", second |-> "absent"]',
    ],
    alternativeWitnesses: [
      [
        'recorded = {"second"}',
        'child = [first |-> "absent", second |-> "gated"]',
      ],
      [
        'recorded = {"second"}',
        'child = [first |-> "gated", second |-> "gated"]',
      ],
      [
        'recorded = {"second"}',
        'child = [first |-> "committed", second |-> "gated"]',
      ],
    ],
    additionalControls: [
      {
        name: "bind-before-commit",
        negative: true,
        fields: [
          'child = [first |-> "uncommitted-bind", second |-> "absent"]',
          "recorded = {}",
        ],
        alternativeWitnesses: [
          [
            'child = [first |-> "absent", second |-> "uncommitted-bind"]',
            "recorded = {}",
          ],
          [
            'child = [first |-> "gated", second |-> "uncommitted-bind"]',
            "recorded = {}",
          ],
          [
            'child = [first |-> "committed", second |-> "uncommitted-bind"]',
            "recorded = {}",
          ],
        ],
      },
      {
        name: "dead-authorization",
        negative: true,
        invariant: "NoDeadAuthorizedBind",
        fields: ["lateBind = TRUE", 'phase = "dead"'],
      },
    ],
  },
  {
    // Loopback TCP publication of Compose `ports`: one listener per host
    // port, no forwarding to a replaced container, no recovery of a live
    // owner, no listener after acknowledged stop; see tests/models/tla/README.md.
    name: "loopback-port-publication",
    module: "LoopbackPort",
    states: 1008,
    invariant: "Safe",
    fields: ["retiredLive = TRUE", "alive = [a |-> TRUE, b |-> TRUE]"],
    alternativeWitnesses: [
      ["retiredLive = TRUE", "alive = [a |-> FALSE, b |-> TRUE]"],
      ["retiredLive = TRUE", "alive = [a |-> TRUE, b |-> FALSE]"],
    ],
    additionalControls: [
      {
        name: "no-probe",
        negative: true,
        fields: ["shared = TRUE", 'holders = {"a", "foreign"}'],
        // TLC's two workers may report either owner as the second listener.
        alternativeWitnesses: [["shared = TRUE", 'holders = {"b", "foreign"}']],
      },
      {
        name: "stale-target",
        negative: true,
        fields: ["staleForward = TRUE", "target = [a |-> 0, b |-> 0]"],
      },
      {
        name: "ack-before-close",
        negative: true,
        fields: ["ackedListening = TRUE", 'holders = {"a"}'],
        alternativeWitnesses: [["ackedListening = TRUE", 'holders = {"b"}']],
      },
    ],
  },
  {
    // HACK-2576: one run's recovery history across repeated pool stops. Positive:
    // the oldest proven finished record makes room, and files that cannot be
    // proven finished are not counted. `negative` is the refusal at the bound
    // (counting every file with the prefix), which strands the stopped run.
    name: "recovery-archive-bound",
    module: "ArchiveBound",
    states: 75,
    invariant: "AlwaysRecoverable",
    fields: ['phase = "stopped"', 'intent = "complete"'],
  },
  {
    name: "publication",
    module: "Publication",
    states: 16,
    invariant: "Safe",
    fields: ['process = "native"', "intent = FALSE"],
  },
  {
    name: "fence-first",
    module: "First",
    negativeModule: "FirstBroken",
    states: 24,
    invariant: "Safe",
    fields: ["occupied = TRUE", "recovered = TRUE"],
  },
  {
    name: "fence-pending",
    module: "Fence",
    negativeModule: "FenceBroken",
    states: 7,
    invariant: "Safe",
    fields: ['phase = "stopped"', "alive = TRUE"],
  },
  {
    name: "relay-staging",
    module: "Stage",
    negativeModule: "StageBroken",
    states: 9,
    invariant: "Safe",
    fields: ['phase = "discarded"', "alive = TRUE"],
  },
  {
    // Shared helper instance lifecycle-session ownership (HACK-1142): the
    // controller's session decision, the locked creation transaction
    // (revalidate, publish, create, environment, record) and its failure
    // outcomes and cleanup, fenced process launches, the locked conditional
    // finalize, bounded mux calls that settle under the lock (with controls
    // for abandoned calls and timeouts read as absence), creator cleanup by
    // session epoch, and a down whose session stop fails; see
    // tests/models/tla/README.md.
    name: "shared-helper-instance",
    module: "Instance",
    states: 7649,
    invariant: "SessionSafe",
    fields: [
      'session = "absent"',
      'epoch = <<"b", "adopted">>',
      'pc = [a |-> "done", b |-> "succeeded"]',
    ],
    // TLC's two workers may report either up as the adopter, and the kill
    // may land after the adopter's Succeed (reported at Cleanup).
    alternativeWitnesses: [
      [
        'session = "absent"',
        'epoch = <<"a", "adopted">>',
        'pc = [a |-> "succeeded", b |-> "done"]',
      ],
    ],
    additionalControls: [
      {
        name: "no-revalidation",
        negative: true,
        invariant: "Reclaimable",
        fields: ['session = "alive"', 'token = "a"', 'entry = "b"'],
        alternativeWitnesses: [
          ['session = "alive"', 'token = "b"', 'entry = "a"'],
        ],
      },
      {
        name: "epoch-failure-unstopped",
        negative: true,
        invariant: "Reclaimable",
        fields: ['session = "alive"', 'token = "a"', 'entry = "none"'],
        alternativeWitnesses: [
          ['session = "alive"', 'token = "b"', 'entry = "none"'],
        ],
      },
      {
        name: "stale-finalize",
        negative: true,
        invariant: "Reclaimable",
        fields: ['session = "alive"', 'token = "b"', 'entry = "a"'],
        // TLC's two workers may report either up as the displaced one.
        alternativeWitnesses: [
          ['session = "alive"', 'token = "a"', 'entry = "b"'],
        ],
      },
      {
        name: "abandoned-create",
        negative: true,
        invariant: "Reclaimable",
        fields: ['session = "alive"', 'token = "a"', 'entry = "none"'],
        alternativeWitnesses: [
          ['session = "alive"', 'token = "b"', 'entry = "none"'],
          ['session = "alive"', 'token = "a"', 'entry = "b"'],
          ['session = "alive"', 'token = "b"', 'entry = "a"'],
        ],
      },
      {
        name: "abandoned-replace",
        negative: true,
        invariant: "SessionSafe",
        fields: [
          'session = "absent"',
          'pc = [a |-> "succeeded", b |-> "done"]',
        ],
        // The stale kill can land before or after the victim's Succeed;
        // either up can be the victim.
        alternativeWitnesses: [
          ['session = "absent"', 'pc = [a |-> "done", b |-> "succeeded"]'],
        ],
      },
      {
        name: "unlocked-failure-cleanup",
        negative: true,
        invariant: "SessionSafe",
        fields: [
          'session = "absent"',
          'pc = [a |-> "done", b |-> "succeeded"]',
        ],
        // The stale kill can land before or after the victim's Succeed;
        // either up can be the victim.
        alternativeWitnesses: [
          ['session = "absent"', 'pc = [a |-> "succeeded", b |-> "done"]'],
        ],
      },
      {
        name: "unfenced-launch",
        negative: true,
        invariant: "NoForeignLaunch",
        fields: ["foreign = TRUE", 'token = "b"', 'entry = "b"'],
        alternativeWitnesses: [
          ["foreign = TRUE", 'token = "a"', 'entry = "a"'],
        ],
      },
      {
        name: "release-on-failed-stop",
        negative: true,
        invariant: "HelpersKeptForSession",
        fields: ['down = "failed"', "released = TRUE", 'session = "alive"'],
      },
      {
        name: "timeout-as-absence",
        negative: true,
        invariant: "Reclaimable",
        fields: ['session = "alive"', 'token = "a"', 'entry = "b"'],
        alternativeWitnesses: [
          ['session = "alive"', 'token = "b"', 'entry = "a"'],
        ],
      },
    ],
  },
  {
    name: "service-restart-policy",
    module: "RestartPolicy",
    states: 134,
    invariant: "NoIncarnationAfterStop",
    fields: [
      'phase = "stopping"',
      'policy = "armed"',
      'engine = "running"',
      "lateStart = TRUE",
    ],
    // DaemonRestart needs a present container, so a stop-requested phase is
    // either stopping or, after terminal proof, stopped.
    alternativeWitnesses: [
      [
        'phase = "stopped"',
        'policy = "armed"',
        'engine = "running"',
        "lateStart = TRUE",
      ],
    ],
    additionalControls: [
      {
        name: "rebind-reachable",
        negative: true,
        invariant: "NeverRebound",
        fields: ['phase = "serving"', 'engine = "running"', "bound = 2"],
        alternativeWitnesses: [
          ['phase = "serving"', 'engine = "running"', "bound = 3"],
        ],
      },
      {
        name: "unproved-terminal",
        negative: true,
        invariant: "TerminalProof",
        fields: [
          'phase = "stopped"',
          'engine = "running"',
          "cancelled = TRUE",
          "unsafeTerminal = TRUE",
        ],
        // A non-terminal engine is either running or has a pending restart.
        alternativeWitnesses: [
          [
            'phase = "stopped"',
            'engine = "restarting"',
            "cancelled = TRUE",
            "unsafeTerminal = TRUE",
          ],
        ],
      },
      {
        name: "stale-generation",
        negative: true,
        invariant: "NoStaleIncarnation",
        fields: [
          'phase = "serving"',
          'engine = "restarting"',
          "bound = 1",
          "staleUse = TRUE",
        ],
        alternativeWitnesses: restartPolicyStaleUses
          .slice(1)
          .map((use) => [
            'phase = "serving"',
            `engine = "${use.engine}"`,
            `bound = ${use.bound}`,
            "staleUse = TRUE",
          ]),
      },
      {
        name: "completion-reachable",
        negative: true,
        invariant: "NeverRemoved",
        fields: [
          'phase = "removed"',
          'engine = "absent"',
          'policy = "no"',
          "unsafeTerminal = FALSE",
          "lateStart = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-build-base-scheduling",
    module: "BaseScheduling",
    states: 12,
    invariant: "NoForegroundImport",
    fields: ['phase = "solving"', "foregroundDownload = TRUE"],
    additionalControls: [
      {
        name: "unsafe-overlap",
        negative: true,
        invariant: "OnlyIdleRetention",
        fields: ['phase = "stopping"', "retention = TRUE"],
      },
    ],
  },
  {
    name: "native-build-alias",
    module: "BuildAlias",
    states: 23,
    invariant: "BaseSurvives",
    fields: ["base = FALSE", "alias = FALSE"],
    additionalControls: [
      {
        name: "old-order",
        negative: true,
        invariant: "CanRecover",
        fields: ['phase = "blocked"', "keeper = FALSE", "alias = TRUE"],
      },
      {
        name: "unsafe-remote",
        negative: true,
        invariant: "NoRegistryFallback",
        fields: ["wire = TRUE", 'phase = "solving"'],
      },
      {
        name: "unsafe-sweep",
        negative: true,
        invariant: "NoLiveSweep",
        fields: ["sweptLive = TRUE", "alias = FALSE"],
      },
    ],
  },
  {
    name: "native-keeper-reclaim",
    module: "KeeperReclaim",
    states: 5,
    invariant: "PinPreservesImage",
    fields: ['fence = "pinning"', "keeper = FALSE"],
  },
  {
    name: "native-build-batch",
    module: "BuildBatch",
    states: 296,
    invariant: "NoLiveReturn",
    fields: ["result = -2"],
    additionalControls: [
      {
        name: "cancel-wins",
        negative: true,
        invariant: "FirstOutcome",
        fields: ["active = {}"],
      },
    ],
  },
  {
    name: "native-build-retention",
    module: "BuildRetention",
    states: 6181,
    invariant: "NoReclaimReferenced",
    fields: ["refs = {1}", "removed = 1", "fence = FALSE"],
    // Two-worker TLC can first reclaim image 2; require the same exact
    // referenced-image violation rather than accepting an arbitrary failure.
    alternativeWitnesses: [["refs = {2}", "removed = 2", "fence = FALSE"]],
    additionalControls: [
      {
        name: "foreign-adoption",
        negative: true,
        invariant: "NoForeignAdoption",
        fields: [
          'receipt = [phase |-> "verified", image |-> 2, inc |-> 1]',
          "owner = <<1, 0, 0>>",
        ],
        alternativeWitnesses: [
          [
            'receipt = [phase |-> "verified", image |-> 1, inc |-> 1]',
            "owner = <<0, 1, 0>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 3, inc |-> 1]',
            "owner = <<1, 0, 0>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 3, inc |-> 1]',
            "owner = <<0, 1, 0>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 1, inc |-> 1]',
            "owner = <<0, 0, 1>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 2, inc |-> 1]',
            "owner = <<0, 0, 1>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 2, inc |-> 1]',
            "owner = <<1, 0, 1>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 3, inc |-> 1]',
            "owner = <<1, 1, 0>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 2, inc |-> 2]',
            "owner = <<2, 0, 0>>",
          ],
          [
            'receipt = [phase |-> "verified", image |-> 1, inc |-> 2]',
            "owner = <<0, 2, 0>>",
          ],
        ],
      },
      {
        name: "down-under-build",
        negative: true,
        invariant: "DownNotUnderBuild",
        fields: ['build = "running"', "engineUp = FALSE", "fence = TRUE"],
      },
    ],
  },
  {
    name: "host-root-retirement",
    module: "HostRootRetirement",
    states: 18,
    invariant: "PreserveReferences",
    fields: ['phase = "Quarantined"', 'reference = "Recoverable"'],
  },
  {
    name: "relay-fence",
    module: "RelayFence",
    negativeModule: "RelayFenceBroken",
    states: 16,
    invariant: "Safe",
    fields: ["retired = <<1>>", "alive = 1"],
    alternativeWitnesses: [
      ["retired = <<1, 2>>", "alive = 1"],
      ["retired = <<1, 2>>", "alive = 2"],
    ],
  },
  {
    // HACK-2097: `down --recover` after a lost foreground whose graph owner
    // still runs and then stops itself (its publication reading `uncertain`
    // mid-retirement), dies at any point of its run or its stop, or loses its
    // publication. `negative` is the code before: a running selection whose
    // stop found the owner gone refused without naming a working step.
    // `no-settle` reselects without the bounded wait and refuses an owner
    // still exiting. `unconfirmed-absent` accepts a retired publication
    // without the stopped-receipt check and reports a false success.
    name: "native-down-lost-frontend",
    module: "DownLostFrontend",
    states: 57,
    invariant: "NoDeadEnd",
    fields: ['pc = "refused"', 'why = "unnamed"', "reselected = FALSE"],
    additionalControls: [
      {
        name: "no-settle",
        negative: true,
        invariant: "NoDeadEnd",
        fields: ['pc = "refused"', 'why = "unnamed"', "reselected = TRUE"],
      },
      {
        name: "unconfirmed-absent",
        negative: true,
        invariant: "DoneIsStopped",
        fields: ['pc = "done"', 'graph = "ready"', "vanished = TRUE"],
      },
    ],
  },
  {
    // HACK-2823: a lost-foreground `hack down` killed mid-recovery, then a
    // plain or forced `runtime down`. `negative` and `name-again` are the
    // refusal that said "run hack down again"; `no-start` the recovery that got
    // no pool start once its run read removed; `plain-stop` the unguarded stop.
    name: "native-authored-killed-recovery",
    module: "KilledRecovery",
    states: 131,
    invariant: "NoDeadEnd",
    fields: ['cli = "refused"', 'why = "again"', 'intent = "pending"'],
    additionalControls: [
      {
        name: "ps-stale",
        negative: true,
        invariant: "NoStalePs",
        fields: ['ps = "stale-accepted"'],
      },
      {
        name: "ps-refused",
        negative: true,
        invariant: "PsReadsPending",
        fields: ['pool = "stopped"', 'intent = "pending"', 'ps = "refused"'],
      },
      {
        name: "name-again",
        negative: true,
        invariant: "NoDeadEnd",
        fields: ['cli = "refused"', 'why = "again"', 'intent = "pending"'],
      },
      {
        name: "no-start",
        negative: true,
        invariant: "NoDeadEnd",
        fields: [
          'pool = "stopped"',
          'cli = "refused"',
          'why = "recover"',
          'intent = "pending"',
        ],
      },
      {
        name: "plain-stop",
        negative: true,
        invariant: "NoPlainStopUnderRecovery",
        fields: [
          'pool = "stopped"',
          'stoppedBy = "plain"',
          'intent = "pending"',
        ],
      },
    ],
  },
  {
    // HACK-2775, HACK-2780: a native authored foreground `hack up` whose
    // frontend is killed (or whose terminal closes) while its detached graph
    // owner runs a ready graph, then `hack down`. `positive` is a project with
    // down hooks and host processes (plain `hack down` takes over the lost
    // frontend's stop in its order); `positive-no-hooks` the self-stopping
    // owner of #1298; `old-owner` an owner that never stops itself, taken
    // over after the wait. `negative` is the code before #1298;
    // `finished-publication`, `no-wait` and `ready-only` its rejected
    // variants; `no-takeover` the hook path before HACK-2780. The hook
    // controls break one rule each: `self-stop-hooks` (the owner stops
    // without down.before), `replay-before` (a rerun runs it again),
    // `retire-before-hosts`, `after-without-before` and `unmarked-resume`
    // (a takeover resume without the cleanup mark).
    name: "native-authored-lost-frontend",
    module: "AuthoredLostFrontend",
    states: 224,
    invariant: "NoDeadEnd",
    fields: ['pc = "refused"', 'why = "unnamed"', 'owner = "running"'],
    additionalControls: [
      { name: "positive-no-hooks", negative: false, states: 230 },
      { name: "old-owner", negative: false, states: 122 },
      {
        // HACK-2797: a fixed 3 s census on a loaded host: the wait's expired
        // first census read as a present frontend, and the recovery ran
        // against an owner still running.
        name: "census-fixed",
        negative: true,
        invariant: "NoLiveRecovery",
        fields: ['pc = "recover"', "slow = TRUE", 'owner = "running"'],
        alternativeWitnesses: [
          ['pc = "recover"', "slow = TRUE", 'owner = "stopping"'],
        ],
      },
      {
        // HACK-2797: the same host past the wait: forty censuses outran the
        // recovery's fixed 90 s budget, a refusal whose rerun refused again.
        name: "census-fixed-budget",
        negative: true,
        invariant: "NoDeadEnd",
        fields: ['pc = "refused"', 'why = "unnamed"', "slow = TRUE"],
      },
      {
        // HACK-2780 review: a resume that ignored the takeover mark retired
        // the records of an owner that kept its publication.
        name: "unmarked-resume",
        negative: true,
        invariant: "DoneIsStopped",
        fields: ['pc = "done"', "pub = TRUE", "marked = FALSE"],
      },
      {
        name: "finished-publication",
        negative: true,
        invariant: "NoDeadEnd",
        fields: [
          'pc = "refused"',
          'why = "unnamed"',
          'graph = "removed"',
          "pub = FALSE",
        ],
      },
      {
        name: "no-wait",
        negative: true,
        invariant: "NoDeadEnd",
        fields: ['pc = "refused"', 'why = "unnamed"', 'owner = "running"'],
        alternativeWitnesses: [
          ['pc = "refused"', 'why = "unnamed"', 'owner = "stopping"'],
        ],
      },
      {
        name: "ready-only",
        negative: true,
        invariant: "NoDeadEnd",
        fields: [
          'pc = "refused"',
          'why = "unnamed"',
          'graph = "removed"',
          "pub = TRUE",
        ],
      },
      {
        name: "no-takeover",
        negative: true,
        invariant: "NoDeadEnd",
        fields: [
          'pc = "refused"',
          'why = "unnamed"',
          'owner = "running"',
          'hosts = "running"',
        ],
      },
      {
        name: "self-stop-hooks",
        negative: true,
        invariant: "BeforeGatesStop",
        fields: ['stoppedBy = "owner-self"', 'before = "none"'],
      },
      {
        name: "replay-before",
        negative: true,
        invariant: "HooksAtMostOnce",
        fields: ["beforeRuns = 2"],
      },
      {
        name: "retire-before-hosts",
        negative: true,
        invariant: "HostsBeforeRetire",
        fields: ["records = FALSE", 'hosts = "running"'],
      },
      {
        name: "after-without-before",
        negative: true,
        invariant: "AfterOnlyAfterRemoved",
        fields: ['after = "done"', 'before = "failed"'],
      },
    ],
  },
  {
    // HACK-2456: a pool that stops or dies under a live run. Positive: the
    // stopped-pool recovery plus recovery from any earlier boot of the pool,
    // with every fault (other boots, a stop between a recovery's boot and its
    // graph recovery). The failing controls document the old predecessor-only
    // rule: `negative` is `next` before HACK-2456, `by-hand` adds an unnamed
    // `runtime up`, `strict` keeps predecessor-only recovery while something
    // else boots the pool, `crash-in-recovery` lets the pool stop between the
    // recovery's boot and its graph recovery: each reaches a dead end.
    name: "native-pool-stop",
    module: "PoolStop",
    states: 210,
    invariant: "NoDeadEnd",
    fields: [
      'pool = "stopped"',
      'run = "ready"',
      'owner = "dead"',
      "pub = TRUE",
    ],
    additionalControls: [
      {
        name: "by-hand",
        negative: true,
        fields: [
          'pool = "running"',
          "runBoot = 1",
          "boot = 3",
          'owner = "dead"',
        ],
        // TLC's two workers may report the same dead end one boot later, after
        // an extra `runtime up` and stop before the start (fault bound 3).
        alternativeWitnesses: [
          ['pool = "running"', "runBoot = 2", "boot = 4", 'owner = "dead"'],
          ['pool = "running"', "runBoot = 1", "boot = 4", 'owner = "dead"'],
        ],
      },
      {
        name: "strict",
        negative: true,
        fields: [
          'pool = "running"',
          "runBoot = 1",
          "boot = 3",
          'owner = "dead"',
        ],
      },
      {
        name: "crash-in-recovery",
        negative: true,
        fields: [
          'pool = "running"',
          "runBoot = 1",
          "boot = 3",
          "recovering = TRUE",
        ],
        alternativeWitnesses: [
          ['pool = "running"', "runBoot = 2", "boot = 4", "recovering = TRUE"],
        ],
      },
      // The shared HTTPS owner (HACK-2456, seen on a real VM). `https` is this
      // change for a project with HTTPS routes. Each control turns one part off:
      // the owner never retires when its boot ends, the previous-boot archive
      // cannot prove quiescence, or down --recover does not start a stopped pool
      // for a pending finalization. Each strands the recovered run's lease.
      { name: "https", negative: false, states: 608 },
      {
        name: "https-no-retire",
        negative: true,
        fields: ['https = "live"', "fin = TRUE", 'pool = "running"'],
      },
      {
        name: "https-archive",
        negative: true,
        fields: ['https = "records"', "fin = TRUE", 'pool = "running"'],
      },
      {
        // HACK-2550: a completed recovery whose archive could not run before its
        // boot ended (z338, z282) is stranded when the archive stays bound to
        // the recovery's own boot.
        name: "https-finish-bound",
        negative: true,
        fields: ['https = "records"', "fin = TRUE", 'pool = "running"'],
      },
      {
        name: "https-stopped",
        negative: true,
        // All first violations have a retired HTTPS owner and a free port.
        fields: stoppedHttpsWitnessFields,
      },
      {
        // HACK-2550: the archive's port claim binds with address reuse so the
        // retired Caddy's TIME_WAIT does not block it; binding the wildcard alone,
        // without the exact claim of every local address, it would archive over
        // a live specific-address listener.
        name: "reuse-no-check",
        negative: true,
        invariant: "NoArchiveOverListener",
        fields: ['port = "listener"', "overListener = TRUE", 'https = "none"'],
      },
      // HACK-2535: another project's `up` stops an idle running pool to add its
      // share. A run that became live before that stop is never stopped by it;
      // without the second idle check right before the guest stops, a start
      // between the two checks is.
      { name: "idle-restart", negative: false, states: 302 },
      {
        name: "idle-restart-one-check",
        negative: true,
        invariant: "NoRestartOverLiveRun",
        fields: ["stoppedLive = TRUE", 'pool = "stopped"', 'run = "ready"'],
      },
      // PR #1378: after `hack down` leaves the pool idle, a detached worker waits
      // 15 s before reclaiming guest memory (`sync`, `drop_caches=3`,
      // `compact_memory=1`). Dispatch and guest completion are modeled as separate
      // steps: rechecking idleness and boot identity under the host provider lease
      // before dispatch, plus persisting a boot-bound `dispatched` fence that
      // blocks same-boot admission until confirmed settlement or boot end, keeps
      // reclaim from executing underneath a live run.
      // HACK-3457: the start's frontend runs before its receipt, when the
      // worker's idle recheck cannot see it; the start's first step cancels a
      // scheduled reclaim. Without that cancel the reclaim is dispatched under
      // the start.
      { name: "delayed-reclaim", negative: false, states: 922 },
      {
        name: "delayed-reclaim-no-stop-cancel",
        negative: true,
        invariant: "NoRestartOverLiveRun",
        workers: 1,
        fields: [
          "stoppedLive = TRUE",
          "starting = TRUE",
          'pool = "stopped"',
          'run = "none"',
        ],
      },
      {
        name: "delayed-reclaim-no-start-cancel",
        negative: true,
        invariant: "NoReclaimOverLiveRun",
        workers: 1,
        fields: [
          "reclaimedLive = TRUE",
          "starting = TRUE",
          'reclaim = "dispatched"',
          'run = "none"',
        ],
      },
      {
        name: "delayed-reclaim-no-recheck",
        negative: true,
        invariant: "NoReclaimOverLiveRun",
        workers: 1,
        fields: ["reclaimedLive = TRUE", 'pool = "running"', 'run = "ready"'],
      },
      {
        name: "delayed-reclaim-no-fence",
        negative: true,
        invariant: "NoReclaimOverLiveRun",
        workers: 1,
        fields: [
          "reclaimedLive = TRUE",
          'reclaim = "dispatched"',
          'pool = "running"',
          'run = "ready"',
        ],
      },
      // HACK-2477: a plain `runtime down` refuses while a run is live; only
      // `--force` stops the pool under it. Without the refusal the plain down
      // stops the pool under a ready run.
      {
        name: "down-no-refusal",
        negative: true,
        invariant: "NoDownOverLiveRun",
        fields: ["downOverLive = TRUE", 'pool = "stopped"', 'run = "ready"'],
      },
      // HACK-2715 (seen on a real VM): a native-authored project shares the pool.
      // After `runtime down --force` (or a crash) each project comes back by its
      // own commands (`CanComeUp`, `NativeCanComeUp`). Each control is `next`
      // before the fix for one part: admission refused the native run of the
      // ended boot, so the Compose start was refused for good; the native
      // recovery accepted only its own boot; its down --recover did not start a
      // stopped pool. The review of HACK-2715 adds a native start in progress
      // (`preparing`), a run with boot-bound state that is refused by name
      // (`NativeStranded`), and an owner that outlives the pool (seen on a real
      // VM). Its controls: a start caught mid-way refused by admission and
      // recovery; the live owner's stop same-boot only; `hack down` starting a
      // stopped pool without checking the receipt first.
      { name: "two-projects", negative: false, states: 12_290 },
      {
        name: "admission-ended-boot",
        negative: true,
        invariant: "CanComeUp",
        fields: ['nrun = "preparing"', "nrunBoot = 1"],
        alternativeWitnesses: [
          ['nrun = "ready"', "nrunBoot = 1"],
          ['nrun = "preparing"', "nrunBoot = 2"],
          ['nrun = "ready"', "nrunBoot = 2"],
        ],
      },
      {
        name: "native-same-boot",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: ['pool = "running"', 'nrun = "preparing"', 'nowner = "dead"'],
        alternativeWitnesses: [
          ['pool = "running"', 'nrun = "ready"', 'nowner = "dead"'],
        ],
      },
      {
        name: "native-stopped-pool",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: ['pool = "stopped"', 'nrun = "preparing"', 'nowner = "dead"'],
        alternativeWitnesses: [
          ['pool = "stopped"', 'nrun = "ready"', 'nowner = "dead"'],
          ['pool = "stopped"', 'nrun = "ready"', 'nowner = "live"'],
        ],
      },
      {
        name: "native-mid-start",
        negative: true,
        invariant: "CanComeUp",
        fields: ['nrun = "preparing"', 'nowner = "dead"', "nbound = FALSE"],
        alternativeWitnesses: [
          ['nrun = "preparing"', 'nowner = "dead"', "nbound = TRUE"],
        ],
      },
      {
        name: "native-live-owner",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: ['pool = "running"', 'nrun = "ready"', 'nowner = "live"'],
      },
      {
        name: "native-start-unchecked",
        negative: true,
        invariant: "NoWastedPoolStart",
        fields: ["nwasted = TRUE", "nbound = TRUE", 'pool = "running"'],
      },
      // HACK-2715 review round 2: a boot-bound run of an ended boot is refused
      // by name, but its live owner must still be asked to stop (that needs no
      // pool). The old ordering refused before the stop on a stopped pool, so
      // the owner and its publication stayed up: `NativeStranded` no longer
      // accepts a live owner.
      {
        name: "native-bound-owner",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: [
          'pool = "stopped"',
          'nrun = "ready"',
          'nowner = "live"',
          "nbound = TRUE",
        ],
      },
      // HACK-2715 review round 2 (real VM at c1dfac73): `hack down` started a
      // stopped pool, then the live owner's stop did not confirm, and the run
      // was left. The fix asks the owner to stop first, on the stopped pool,
      // and settles the run by the dead-owner recovery in the same command.
      {
        name: "native-stop-after-start",
        negative: true,
        invariant: "DownConfirms",
        fields: [
          "nunconfirmed = TRUE",
          'nowner = "dead"',
          'nrun = "ready"',
          'pool = "running"',
        ],
      },
      // The same VM run: a native owner outlived `runtime down --force`. The fix
      // makes the owner notice that its boot ended and exit, and `--force` waits.
      {
        name: "force-leaves-owner",
        negative: true,
        invariant: "NoOwnerLeftByForce",
        fields: ["forcedOwner = TRUE", 'pool = "stopped"', 'nowner = "live"'],
      },
      // Codex P2 on #1257: a provider that died under the pool leaves its record
      // `running`; only `hack native recover` moved such a pool on. The native
      // `hack down` now runs `runtime recover` first, and owners count a provider
      // proven gone as the end of their boot.
      {
        name: "native-down-on-crash",
        negative: true,
        invariant: "NativeDownActs",
        fields: ['pool = "crashed"', 'nrun = "preparing"'],
        alternativeWitnesses: [['pool = "crashed"', 'nrun = "ready"']],
      },
      // The real-VM regression at 3c88966f: an owner whose pool boot ended
      // returned normally and released its admission lock, which the dead-owner
      // recovery needs. It now ends as a crash would.
      {
        name: "owner-exits-released",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: ['nowner = "gone"', 'nrun = "ready"'],
      },
      // Review round 4 (High): a project with lifecycle hooks took the hook path
      // once its pool boot ended and released the admission lock the same way.
      {
        name: "hook-owner-exits-released",
        negative: true,
        invariant: "NativeCanComeUp",
        fields: ['nowner = "gone"', 'nrun = "ready"', "nhooks = TRUE"],
      },
      // HACK-3007 (seen on a real VM): a native-authored `hack up` needed a pool
      // that was already running and named no command that starts one. It now
      // starts a stopped pool itself, after `runtime recover` when the provider
      // died (`NativeUpActs`, also checked by `two-projects`). The control
      // refuses a stopped or crashed pool as before; it keeps the first boot of
      // a home, since the runner takes no violation of the initial state.
      {
        name: "native-up-stopped-pool",
        negative: true,
        invariant: "NativeUpActs",
        fields: ['pool = "stopped"', 'nrun = "none"', 'nowner = "none"'],
        alternativeWitnesses: [
          ['pool = "crashed"', 'nrun = "none"', 'nowner = "none"'],
        ],
      },
    ],
  },
  {
    // HACK-2524: release a checkout's run mapping whose native home is gone. The
    // positive control releases when the path no longer holds the home and no
    // process names it; `negative` is today (the clean-stop release from the
    // home's own records), which strands a deleted, moved or replaced home.
    // The recorded path can be replaced before the old processes exit.
    // `path-only` ignores the
    // process scan and releases while the home's run is still alive.
    name: "native-run-mapping-release",
    module: "MappingRelease",
    states: 21,
    invariant: "NoStrandedMapping",
    fields: ['home = "deleted"', 'mapping = "held"', "procs = FALSE"],
    alternativeWitnesses: [
      ['home = "moved"', 'mapping = "held"', "procs = FALSE"],
      ['home = "replaced"', 'mapping = "held"', "procs = FALSE"],
    ],
    additionalControls: [
      {
        name: "path-only",
        negative: true,
        invariant: "NeverReleaseLive",
        fields: ['mapping = "released"', "procs = TRUE", "unsafe = TRUE"],
      },
    ],
  },
  {
    // HACK-3550: an empty replacement daemon cannot speak for the original.
    // Remove one check per safety control. The last three demonstrate progress.
    name: "native-compose-engine",
    module: "ComposeEngine",
    states: 84,
    invariant: "OnlyOriginal",
    fields: ['selected = "B"', 'running = {"A", "B"}', "pending = TRUE"],
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "final",
        negative: true,
        invariant: "VerifiedReady",
        fields: ['phase = "ready"', 'committedBy = "B"', "pending = FALSE"],
        workers: 1,
      },
      {
        name: "recovery",
        negative: true,
        invariant: "ConfirmedStop",
        fields: ['phase = "stopped"', 'committedBy = "B"', 'running = {"A"}'],
        workers: 1,
      },
      {
        name: "forget",
        negative: true,
        invariant: "KeepFacts",
        fields: ['selected = "B"', "volume = TRUE", "retained = FALSE"],
        workers: 1,
      },
      {
        name: "rebind",
        negative: true,
        invariant: "Released",
        fields: ['phase = "rebound"', 'committedBy = "B"', "retained = TRUE"],
        workers: 1,
      },
      {
        name: "ready",
        negative: true,
        invariant: "NeverReady",
        fields: ['phase = "ready"', 'committedBy = "A"', 'running = {"A"}'],
        workers: 1,
      },
      {
        name: "reset",
        negative: true,
        invariant: "NeverReset",
        fields: ['phase = "reset"', "volume = FALSE", "retained = FALSE"],
        workers: 1,
      },
      {
        name: "rebound",
        negative: true,
        invariant: "NeverRebound",
        fields: ['phase = "rebound"', 'committedBy = "B"', "retained = FALSE"],
        workers: 1,
      },
    ],
  },
  {
    // HACK-3019: `hack down --remove-data` for a native-format project on the
    // Compose backend. `negative` removes without the identity check, so a
    // volume another owner replaced is removed; `by-name` also selects by name
    // prefix; `no-stop` removes after an unconfirmed stop. The two reachability
    // controls show a full removal and a reported partial one.
    name: "native-compose-remove-data",
    module: "RemoveData",
    states: 69,
    invariant: "OnlyOwned",
    fields: ['pc = "removing"', "removedForeign = TRUE", "similar = TRUE"],
    negativeWorkers: 1,
    additionalControls: [
      {
        name: "by-name",
        negative: true,
        invariant: "OnlyOwned",
        fields: ["similar = FALSE", "removedForeign = TRUE"],
        workers: 1,
      },
      {
        name: "no-stop",
        negative: true,
        invariant: "NoRemovalWithoutStop",
        fields: [
          'pc = "removing"',
          "stopConfirmed = FALSE",
          "removedForeign = FALSE",
        ],
        workers: 1,
      },
      {
        name: "slot-first",
        negative: true,
        invariant: "WitnessHasSlot",
        fields: [
          'pc = "removing"',
          "retained = {a, b}",
          "removed = {a}",
          "slots = {b}",
        ],
        workers: 1,
      },
      {
        name: "done-reachable",
        negative: true,
        invariant: "NeverDone",
        fields: [
          'pc = "done"',
          "retained = {}",
          "removed = {a, b}",
          "reported = {a, b}",
        ],
        workers: 1,
      },
      {
        name: "partial-reachable",
        negative: true,
        invariant: "NeverPartial",
        fields: [
          'pc = "partial"',
          "stopConfirmed = TRUE",
          "removedForeign = FALSE",
        ],
        workers: 1,
      },
    ],
  },
  {
    name: "detached-pool-watch",
    module: "DetachedPoolWatch",
    states: 53,
    invariant: "NoStaleCleanup",
    fields: ['phase = "Settled"', "grace = 1", "graph = 2", "stopped = 2"],
    additionalControls: [
      {
        name: "unfenced-serve",
        negative: true,
        fields: [
          'phase = "Settled"',
          "selected = 2",
          "grace = 2",
          "graph = 3",
          "stopped = 3",
        ],
      },
    ],
  },
  {
    // HACK-2096: a foreground start outlives its lost VM by at most the check
    // and the grace, and never ends as a lost VM once its graph has stopped.
    // The negative control is the old unwatched foreground; armed-finishing
    // keeps the watch armed while the start finishes after its graph stopped.
    name: "foreground-pool-watch",
    module: "ForegroundPoolWatch",
    states: 117,
    invariant: "BoundedExit",
    fields: ['phase = "Serving"', "live = FALSE", "watching = FALSE", "t = 4"],
    alternativeWitnesses: [
      ['phase = "Starting"', "live = FALSE", "watching = FALSE", "t = 4"],
      ['phase = "Stopping"', "live = FALSE", "watching = FALSE", "t = 4"],
    ],
    additionalControls: [
      {
        name: "armed-finishing",
        negative: true,
        invariant: "NoExitAfterGraphStopped",
        fields: ['phase = "Exited"', "graphStopped = TRUE", "watching = TRUE"],
      },
    ],
  },
  {
    // HACK-2096: after a foreground up or restart loses its VM, every command
    // its message names is accepted in order, and it withholds a command only
    // where none works, whether the pool watch or the start's own error ends
    // the start. The negative control is PR #1253 at cd0ebff10 (restart named
    // by intent everywhere, lock left held, intent kept, generic error text,
    // brought-back containers unrepaired); keep-intent, leak-lock,
    // intent-message, generic-error and keep-leftover each restore one old
    // rule, and withhold-preparing is a6c4cba (no command before ready).
    // pinned-relay (HACK-2711), no-cross-boot (HACK-2714), failed-only
    // (01ab67fa: only a `failed-retained` lost start) and withhold-requested
    // (#1253's message on the fixed runtime) restore one rule of the runtime or
    // message before the VM-loss recovery fix. live-relay (HACK-2731) is
    // #1273's message once ready, which ignored an unsettled relay startup.
    // no-cross-boot-stop (HACK-2746) is the runtime and message before a stop
    // interrupted at `cleanup-intent` was finished across the boot, and
    // old-stop-advice (HACK-2757) is that runtime with the message before.
    // restart-recovers is the reachability witness of a recovered restart.
    name: "foreground-loss-recovery",
    module: "ForegroundLossRecovery",
    states: 752,
    invariant: "NoRefusedAdvice",
    fields: ['outcome = "refused"', 'lostAt = "Preparing"'],
    alternativeWitnesses: [['outcome = "refused"', 'lostAt = "Requested"']],
    additionalControls: [
      {
        // a8705a39 on a real VM: the start's error wins the race with its
        // own text, and `hack up` (image preparation's advice) refuses.
        name: "generic-error",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          'endedBy = "error"',
          'msg = "genericUp"',
          'lostAt = "Preparing"',
        ],
      },
      {
        // 38347515 (round-4 review): a lost-provider code alone counts as a
        // lost VM, so an ordinary failure on a healthy VM gets lost-VM advice.
        name: "code-without-veto",
        negative: true,
        invariant: "NoFalseLoss",
        fields: ['endedBy = "ordinary"', 'lostAt = "Preparing"'],
      },
      {
        // c624229e (round-5 review): only a running record's pid was read and
        // any record naming the boot vetoed, so a provider that died with the
        // record stuck mid-stop got the start error's own text.
        name: "transitional-veto",
        negative: true,
        invariant: "NoMissedLoss",
        fields: ['endedBy = "error"', "stale = TRUE", 'lostAt = "Preparing"'],
      },
      {
        // Real-VM row 8: containers a lost VM brought back are not removed,
        // so `hack down --recover` cannot confirm the cleanup.
        name: "keep-leftover",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          "leftover = TRUE",
          'msg = "downUp"',
          'lostAt = "Preparing"',
        ],
      },
      {
        name: "keep-intent",
        negative: true,
        invariant: "NoRefusedAdvice",
        ...pendingRestartRefused("FALSE"),
      },
      {
        name: "leak-lock",
        negative: true,
        invariant: "NoRefusedAdvice",
        ...pendingRestartRefused("TRUE"),
      },
      {
        // Only the intent rule differs, and only once ready: the restart lost
        // at GraphReady is told `hack restart`, which refuses after down
        // --recover retired its intent.
        name: "intent-message",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          'kind = "restart"',
          'msg = "downRestart"',
          'lostAt = "GraphReady"',
          'intent = "none"',
        ],
      },
      {
        name: "withhold-preparing",
        negative: true,
        invariant: "NoNeedlessWithholding",
        fields: ['msg = "inspect"', 'lostAt = "Preparing"'],
      },
      {
        // HACK-2711 (real VM): a run with no published port proves its dead
        // owner's relay only by a still-published endpoint, which the owner's
        // unwind removed, so `hack down --recover` refuses
        // (`relay_owner_refused`) once the run was requested.
        name: "pinned-relay",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          "ports = FALSE",
          'msg = "downUp"',
          'lostAt = "Requested"',
        ],
        alternativeWitnesses: [
          [
            'outcome = "refused"',
            "ports = FALSE",
            'msg = "downUp"',
            'lostAt = "GraphReady"',
          ],
        ],
      },
      {
        // HACK-2731 (#1273 review): the message once ready names
        // `hack down --recover` for a run with no published port whose relay
        // startup had not settled; the runtime refuses it
        // (`relay_owner_refused`), since its no-route proof needs a settled
        // relay.
        name: "live-relay",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          "ports = FALSE",
          "settled = FALSE",
          'msg = "downUp"',
          'lostAt = "GraphReady"',
        ],
      },
      {
        // HACK-2746 (real VM, 3 of 3): Ctrl-C, then the VM lost while the
        // receipt read `cleanup-intent`. The message named
        // `hack down --recover`, which kept `runtime_not_running`, and
        // `hack up` refused: no command got the run back.
        name: "no-cross-boot-stop",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          'msg = "downUp"',
          'lostAt = "Stopping"',
        ],
      },
      {
        // HACK-2757 (review of #1290): the runtime that finishes an interrupted
        // stop across the boot, with the message that always named the down.
        // A stop whose dead relay owner cannot be proved (no persisted route
        // and an unsettled relay startup) is then told `hack down --recover`,
        // which the recovery refuses.
        name: "old-stop-advice",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          'msg = "downUp"',
          'lostAt = "Stopping"',
          "ports = FALSE",
          "settled = FALSE",
        ],
      },
      {
        // HACK-2714 (real VM, row 2): no cross-boot retirement of a start lost
        // before ready, so the down keeps `runtime_not_running`.
        name: "no-cross-boot",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          "recorded = TRUE",
          'msg = "downUp"',
          'lostAt = "Requested"',
        ],
      },
      {
        // 01ab67fa (review of #1273): an owner killed mid-restore without its
        // unwind leaves `restoring`, which that runtime did not admit, so the
        // down --recover the message names is refused.
        name: "failed-only",
        negative: true,
        invariant: "NoRefusedAdvice",
        fields: [
          'outcome = "refused"',
          'left = "restoring"',
          'msg = "downUp"',
          'lostAt = "Requested"',
        ],
      },
      {
        // PR #1253's Requested message once the runtime retires that run: a
        // recorded run is told no command though down --recover works.
        name: "withhold-requested",
        negative: true,
        invariant: "NoNeedlessWithholding",
        fields: ['msg = "inspect"', 'lostAt = "Requested"', "recorded = TRUE"],
      },
      {
        name: "restart-recovers",
        negative: true,
        invariant: "NoRestartRecovery",
        fields: ['kind = "restart"', 'outcome = "ok"', 'lostAt = "Preparing"'],
        alternativeWitnesses: [
          ['kind = "restart"', 'outcome = "ok"', 'lostAt = "GraphReady"'],
          ['kind = "restart"', 'outcome = "ok"', 'lostAt = "Serving"'],
        ],
      },
    ],
  },
  {
    // HACK-2440 (c, d), HACK-2416: a patient first request, no failure on one
    // doubtful reading, and a host-side bound on "starting". Slow, refusing and
    // hanging apps; `legacy` runs the steady cadence before the first success.
    name: "probe-readiness",
    module: "ProbeReadiness",
    states: 175_757,
    invariant: "OneCompile",
    fields: ["restarts = 1", 'app = "slow"'],
    alternativeWitnesses: [["restarts = 1", 'app = "hanging"']],
    additionalControls: [
      { name: "legacy", negative: false, states: 132_615 },
      {
        name: "no-host-bound",
        negative: true,
        invariant: "BoundedStarting",
        fields: ['verdict = "starting"', "skewed = TRUE", "vt = 15"],
      },
      {
        name: "no-tolerance",
        negative: true,
        invariant: "NoFalseFailure",
        fields: ['verdict = "unhealthy"', 'app = "slow"'],
      },
      {
        // Reachability: the positive run does exhaust retries.
        name: "exhausts",
        negative: true,
        invariant: "NeverExhausted",
        fields: ['health = "unhealthy"', "failures = 2"],
      },
      {
        name: "tight-bound",
        negative: true,
        invariant: "NoPrematureFailure",
        fields: ['verdict = "unhealthy"', 'vh = "starting"'],
      },
    ],
  },
  {
    name: "pool-emulation",
    module: "Emulation",
    states: 13,
    invariant: "NoUntranslatedAmd64",
    fields: [
      "amd64 = TRUE",
      "intent = TRUE",
      "config = FALSE",
      "registered = FALSE",
      "engine = TRUE",
    ],
    additionalControls: [
      {
        name: "running-upgrade",
        negative: true,
        invariant: "EngineMatchesIntent",
        fields: [
          'phase = "running"',
          "intent = TRUE",
          "config = FALSE",
          "engine = TRUE",
        ],
      },
    ],
  },
  {
    name: "targeted-start",
    module: "TargetedStart",
    states: 1229,
    invariant: "OwnedEffects",
    fields: [
      'phase = "Extending"',
      'receipt = {"web", "redis"}',
      "containers = [web |-> 1, cache |-> 2, redis |-> 0, api |-> 0, unused |-> 0]",
    ],
    additionalControls: [
      {
        name: "replace-existing",
        negative: true,
        invariant: "PreserveExisting",
        fields: [
          'phase = "Extending"',
          "containers = [web |-> 2, cache |-> 0, redis |-> 0, api |-> 0, unused |-> 0]",
        ],
      },
      {
        name: "unproved-cancellation",
        negative: true,
        invariant: "ConfirmedCancelHasReply",
        fields: [
          'phase = "Extending"',
          'client = "Confirmed"',
          'reply = "None"',
        ],
      },
    ],
  },
  // The CI tier bounds one VM boot with two specs; positive-reboot covers two
  // boots with one spec. Witnesses omit `cur` and `intents`: the initial spec
  // value is free and two-worker TLC reports either one.
  {
    name: "start-graph",
    module: "StartGraph",
    states: 1_656_372,
    invariant: "NoEffectWithoutIntent",
    fields: ["intents = {}", "acted = TRUE", 'up = "running"'],
    additionalControls: [
      { name: "positive-reboot", negative: false, states: 81_534 },
      {
        name: "ignore-deps",
        negative: true,
        invariant: "DepsBeforeStart",
        fields: [
          startGraphBad("start"),
          "rgen = [a |-> 0, b |-> 1]",
          'up = "running"',
        ],
      },
      {
        name: "no-publish-fence",
        negative: true,
        invariant: "NoPublishToReplaced",
        fields: [startGraphBad("publish"), "route = [a |-> 1, b |-> 0]"],
      },
      {
        name: "reuse-by-name",
        negative: true,
        invariant: "ReturnIsCurrent",
        fields: [startGraphBad("return"), "boot = 1", 'up = "returned"'],
      },
      {
        name: "no-unpublish",
        negative: true,
        invariant: "NoReplaceWhileRouted",
        fields: [
          startGraphBad("replace"),
          "route = [a |-> 1, b |-> 0]",
          "nextGen = [a |-> 3, b |-> 1]",
        ],
      },
      {
        name: "keep-across-boot",
        negative: true,
        invariant: "ReturnIsCurrent",
        // Without the boot fence a dependent may also start on a stale
        // dependency, so both flags are set.
        fields: [
          startGraphBad("start", "return"),
          "boot = 2",
          'up = "returned"',
        ],
        alternativeWitnesses: [
          [startGraphBad("return"), "boot = 2", 'up = "returned"'],
        ],
      },
      {
        name: "blind-retry",
        negative: true,
        invariant: "OneContainerPerService",
        fields: ["rgen = [a |-> 2, b |-> 0]", "nextGen = [a |-> 3, b |-> 1]"],
        alternativeWitnesses: [
          ["rgen = [a |-> 0, b |-> 2]", "nextGen = [a |-> 1, b |-> 3]"],
        ],
      },
      {
        // Reachability: an `up` that began on a current, ready and routed
        // project (`base`) returns without planning anything.
        name: "reachable-noop",
        negative: true,
        invariant: "NeverNoOpUp",
        fields: ["base = TRUE", "acted = FALSE", 'up = "returned"'],
      },
    ],
  },
  {
    // HACK-2461: when a stored step result may replace the work, when garbage
    // collection may delete it, and which digest a command uses for a tag.
    // `positive` is the boot class with drift; the slot and cas classes are
    // the two other positives. Each control removes one guard, except
    // `no-epoch`, which removes the boot id together with the observation (the
    // observation alone keeps boot skips sound). A `bad` flag is set only by the
    // action that breaks its invariant, so the flag identifies the failure.
    // `no-epoch` also pins the second boot to tell it from no-verify.
    name: "step-store",
    module: "StepStore",
    states: 1_082_240,
    invariant: "NoUnsoundSkip",
    fields: [
      "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
      "done = TRUE",
    ],
    additionalControls: [
      { name: "positive-slot", negative: false, states: 284_160 },
      { name: "positive-cas", negative: false, states: 184_320 },
      {
        name: "no-verify-slot",
        negative: true,
        fields: [
          "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
          "done = TRUE",
        ],
      },
      {
        name: "no-verify-boot",
        negative: true,
        fields: [
          "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
          "done = TRUE",
        ],
      },
      {
        name: "no-epoch",
        negative: true,
        fields: [
          "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
          "boot = 2",
          "world = {}",
        ],
      },
      {
        name: "late-key",
        negative: true,
        fields: [
          "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
          "done = TRUE",
        ],
      },
      {
        name: "no-pin",
        negative: true,
        invariant: "NoPruneInUse",
        fields: [
          "bad = [pull |-> FALSE, skip |-> FALSE, use |-> TRUE, mixed |-> FALSE, stale |-> FALSE]",
          "pruning = <<0, 0>>",
        ],
      },
      {
        name: "object-first",
        negative: true,
        fields: [
          "bad = [pull |-> FALSE, skip |-> TRUE, use |-> FALSE, mixed |-> FALSE, stale |-> FALSE]",
          "done = TRUE",
        ],
      },
      {
        name: "ignore-ttl",
        negative: true,
        invariant: "NoSilentStaleTag",
        fields: [
          "bad = [pull |-> FALSE, skip |-> FALSE, use |-> FALSE, mixed |-> FALSE, stale |-> TRUE]",
          "resolved = FALSE",
          "offline = FALSE",
        ],
      },
      {
        name: "resolve-per-use",
        negative: true,
        invariant: "OneDigestPerCommand",
        fields: [
          "bad = [pull |-> FALSE, skip |-> FALSE, use |-> FALSE, mixed |-> TRUE, stale |-> FALSE]",
          'cmd = "running"',
        ],
      },
    ],
  },
  {
    // HACK-2461: a file hash reused by stat key under the racy rule. `negative`
    // drops the racy check; `reachability` shows a reused hash is reachable.
    // Witnesses are the violating states themselves (see statKeyedHits).
    name: "stat-keyed-hash",
    module: "StatKeyedHash",
    states: 108_942,
    invariant: "HitIsFresh",
    ...statKeyedHits({ withCtime: true, stale: true }),
    additionalControls: [
      {
        name: "mtime-only",
        negative: true,
        ...statKeyedHits({ withCtime: false, stale: true }),
      },
      {
        name: "racy-at-store",
        negative: true,
        ...statKeyedHits({ withCtime: true, stale: true }),
      },
      {
        name: "reachability",
        negative: true,
        invariant: "NeverHits",
        ...statKeyedHits({ withCtime: true, stale: false }),
      },
    ],
  },
  {
    // HACK-2905: the adopted project's published candidate is pinned by its
    // bytes. Up runs only on the published bytes (an identical save is
    // re-pinned); rollback journals the exact edit, archives it and restores
    // the originals. `negative` checks identity only, `up-no-check` nothing;
    // `discard-edit` drops an edit; `unbound-archive` accepts any file in the
    // edit slot. Witnesses are the violating states.
    name: "adoption-candidate-pin",
    module: "CandidatePin",
    states: 474,
    invariant: "NoRunOnEditedBytes",
    fields: [
      'ranBytes = "edited"',
      'bytes = "edited"',
      'ident = "pinned"',
      'lastUp = "ran"',
      'phase = "active"',
      'shape = "regular"',
    ],
    additionalControls: [
      {
        name: "up-no-check",
        negative: true,
      },
      {
        name: "discard-edit",
        negative: true,
        invariant: "NoLostEdit",
        fields: [
          'phase = "rolledBack"',
          'rolledFrom = "edited"',
          'editSlot = "empty"',
          'originals = "restored"',
          'bytes = "absent"',
        ],
        alternativeWitnesses: [
          [
            'phase = "rolledBack"',
            'rolledFrom = "edited"',
            'editSlot = "foreign"',
            'originals = "restored"',
            'bytes = "absent"',
          ],
        ],
      },
      {
        name: "unbound-archive",
        negative: true,
        invariant: "ArchiveIsTheEdit",
        fields: [
          'phase = "rolledBack"',
          "reported = TRUE",
          'editSlot = "foreign"',
          'originals = "restored"',
          'bytes = "absent"',
        ],
      },
      {
        name: "reachability",
        negative: true,
        invariant: "UpNeverRuns",
        fields: [
          'ranBytes = "published"',
          'lastUp = "ran"',
          'phase = "active"',
        ],
      },
      {
        name: "edit-reported",
        negative: true,
        invariant: "NeverReportsEdit",
        fields: [
          'phase = "rolledBack"',
          "reported = TRUE",
          'editSlot = "edited"',
          "record = TRUE",
        ],
      },
    ],
  },
  {
    // HACK-2905 finish copy: each adopted volume is copied into a new native
    // target, verified, then the native receipt commits (the switch). The
    // negative switches before verification and runs a half copy. A resumed
    // copy without emptying is caught only by the manifest compare:
    // `recopy-no-compare` fails and `recopy-compared` stays safe. The others
    // remove the rollback, original-keeping, abandon and native-start guards.
    // Witnesses are the violating states; the targets are symmetric.
    name: "native-finish-copy",
    module: "FinishCopy",
    states: 176,
    invariant: "NoHalfCopiedVolumeUsed",
    fields: [
      'phase = "finished"',
      'runner = "native"',
      "mounted = [v1 |-> TRUE, v2 |-> TRUE]",
      "verified = [v1 |-> FALSE, v2 |-> FALSE]",
    ],
    additionalControls: [
      {
        name: "recopy-no-compare",
        negative: true,
        fields: [
          'phase = "finished"',
          'runner = "native"',
          'tgt = [v1 |-> "dirty", v2 |-> "full"]',
          "verified = [v1 |-> TRUE, v2 |-> TRUE]",
        ],
        alternativeWitnesses: [
          [
            'phase = "finished"',
            'runner = "native"',
            'tgt = [v1 |-> "full", v2 |-> "dirty"]',
            "verified = [v1 |-> TRUE, v2 |-> TRUE]",
          ],
        ],
      },
      { name: "recopy-compared", negative: false, states: 288 },
      {
        name: "rollback-after-switch",
        negative: true,
        invariant: "NoRollbackAfterSwitching",
        fields: [
          'phase = "active"',
          'rollbackFrom = "switching"',
          "nativeCurrent = FALSE",
        ],
        alternativeWitnesses: [
          [
            'phase = "active"',
            'rollbackFrom = "finished"',
            "nativeCurrent = FALSE",
          ],
        ],
      },
      {
        name: "finish-deletes-original",
        negative: true,
        invariant: "OriginalsNeverDeletedByFinish",
        fields: [
          'phase = "finished"',
          'orig = [v1 |-> "deleted", v2 |-> "deleted"]',
        ],
      },
      {
        name: "abandon-mounted",
        negative: true,
        invariant: "AbandonOnlyUnused",
        fields: [
          "removedMounted = TRUE",
          'tgt = [v1 |-> "absent", v2 |-> "absent"]',
          "nativeCurrent = FALSE",
        ],
      },
      {
        name: "native-before-finished",
        negative: true,
        invariant: "OneOwner",
        fields: [
          'phase = "switching"',
          'runner = "native"',
          "nativeCurrent = TRUE",
        ],
      },
      {
        name: "reachability",
        negative: true,
        invariant: "NeverRunsNative",
        fields: [
          'phase = "finished"',
          'runner = "native"',
          'tgt = [v1 |-> "full", v2 |-> "full"]',
          "verified = [v1 |-> TRUE, v2 |-> TRUE]",
        ],
      },
    ],
  },
  {
    // HACK-2986: the order of reads and effects in a routed adoption. A read
    // in NoEngine keeps its file checks and takes no engine read; an entry
    // read in NoEngine enters a routing proof with the observation already
    // held. Each control drops the engine part of the read that stays and
    // lets the foreign actor change the engine in the gap named by
    // `foreignAt`. `baseline` is the order before the change. `ProofShape`
    // opens one routing proof for candidates T3a and T3b. HACK-2987: a
    // refusal at the store's read rolls the new route claim back
    // (`stranded-claim`); `stranded-before` and `p1-claim` are the order
    // before it. Witnesses are the violating states.
    name: "adoption-routing-reads",
    module: "RoutingReads",
    states: 6245,
    invariant: "NoUnprovenEffect",
    fields: ['bad = {"engine"}', 'foreignAt = "R2"'],
    additionalControls: [
      {
        name: "baseline",
        negative: false,
        states: 6224,
      },
      {
        name: "u0",
        negative: true,
        fields: ['bad = {"begin"}', 'foreignAt = "L"'],
      },
      {
        name: "u0-lease",
        negative: true,
        fields: ['bad = {"use"}', 'foreignAt = "L"'],
      },
      {
        name: "s2",
        negative: true,
        fields: ['bad = {"complete"}', 'foreignAt = "R4"'],
      },
      {
        name: "s3",
        negative: true,
        fields: ['bad = {"commit"}', 'foreignAt = "R6"'],
      },
      {
        name: "p1-generate",
        negative: true,
        fields: ['bad = {"generate"}', 'foreignAt = "B2"'],
      },
      {
        name: "p1-claim",
        negative: true,
        invariant: "NoStrandedClaim",
        fields: [
          'status = "refused"',
          'claims = "held"',
          'phase = "none"',
          'foreignAt = "B5"',
        ],
      },
      {
        name: "p1-prepared",
        negative: true,
        fields: ['bad = {"prepared"}', 'foreignAt = "B5"'],
      },
      {
        name: "q1",
        negative: true,
        fields: ['bad = {"swap"}', 'foreignAt = "Q1"'],
      },
      {
        name: "x2",
        negative: true,
        fields: ['bad = {"releasing"}', 'foreignAt = "K3"'],
      },
      {
        name: "x1-candidate",
        negative: true,
        fields: ['bad = {"restore"}', 'foreignAt = "K1"'],
      },
      {
        name: "no-window",
        negative: true,
        fields: ['bad = {"complete"}', 'proxy = "serving"', 'engine = "ok"'],
      },
      {
        name: "carry-across-effect",
        negative: true,
        invariant: "ReuseRule",
        fields: ['misuse = "R4"'],
      },
      {
        name: "carry-across-unlock",
        negative: true,
        invariant: "ReuseRule",
        fields: ['misuse = "Q1"'],
      },
      {
        name: "keep-staged",
        negative: true,
        invariant: "NothingStagedAfterRefusal",
        fields: ['status = "refused"', "staged = TRUE", 'foreignAt = "R6"'],
      },
      {
        name: "release-before-handoff",
        negative: true,
        invariant: "HandoffOrder",
        fields: ['claims = "released"', 'handoff = "held"'],
      },
      {
        name: "claim-rolled-back",
        negative: false,
        states: 711,
      },
      {
        name: "stranded-claim",
        negative: false,
        states: 95,
      },
      {
        name: "stranded-before",
        negative: true,
        invariant: "NoStrandedClaim",
        fields: [
          'status = "refused"',
          'claims = "held"',
          'phase = "none"',
          'foreignAt = "B7"',
        ],
      },
      {
        name: "done-up",
        negative: true,
        invariant: "NeverDone",
        fields: ['cmd = "up"', 'status = "done"'],
      },
      {
        name: "done-down",
        negative: true,
        invariant: "NeverDone",
        fields: ['cmd = "down"', 'status = "done"'],
      },
      {
        name: "done-adopt",
        negative: true,
        invariant: "NeverDone",
        fields: ['cmd = "adopt"', 'status = "done"'],
      },
      {
        name: "done-rollback",
        negative: true,
        invariant: "NeverDone",
        fields: ['cmd = "rollback"', 'status = "done"'],
      },
      {
        name: "shape-read",
        module: "ProofShape",
        negative: false,
        states: 53,
      },
      {
        name: "shape-window",
        module: "ProofShape",
        negative: false,
        states: 95,
      },
      {
        name: "t3a",
        module: "ProofShape",
        negative: true,
        invariant: "AcceptedSitesOwn",
        fields: [
          'verdict = "accepted"',
          'sites = "foreign"',
          'answered = "own"',
        ],
      },
      {
        name: "t3a-probe",
        module: "ProofShape",
        negative: false,
        states: 44,
      },
      {
        name: "t3b",
        module: "ProofShape",
        negative: false,
        states: 86,
      },
      {
        name: "t3b-transient",
        module: "ProofShape",
        negative: true,
        invariant: "NoBlindRouteRead",
        fields: ['verdict = "accepted"', "blind = TRUE"],
      },
      {
        name: "window-transient",
        module: "ProofShape",
        negative: true,
        invariant: "NoBlindRouteRead",
        fields: ['verdict = "accepted"', "blind = TRUE"],
      },
      {
        name: "shape-accepts",
        module: "ProofShape",
        negative: true,
        invariant: "NeverAccepted",
        fields: ['verdict = "accepted"', 'sites = "own"'],
      },
    ],
  },
  {
    name: "native-image-archive-budget",
    module: "ArchiveBudget",
    states: 168,
    invariant: "Safe",
    fields: ['phase = "Retired"', "retired = 1", "reading = TRUE"],
  },
  {
    name: "native-image-batch",
    module: "ImageBatch",
    states: 3233,
    invariant: "Safe",
    ...imageBatchImportOverlap(),
  },
  {
    name: "native-image-presence",
    module: "ImagePresence",
    states: 7712,
    invariant: "Safe",
    fields: [
      'phase = "ready"',
      'source = "cached"',
      'receipt = "complete"',
      "observed = FALSE",
    ],
    additionalControls: [
      {
        name: "expired-tag",
        negative: true,
        invariant: "TagSafe",
        fields: [
          'mode = "normal"',
          'recorded = "expired"',
          'chose = "recorded"',
        ],
      },
      {
        // HACK-2534. Restores the separate digest pass a cached archive took
        // before import; import's validation already hashes every byte.
        name: "early-digest",
        negative: true,
        invariant: "CachedSingleRead",
        fields: ['source = "cached"', "reads = 2"],
      },
      {
        name: "eviction",
        negative: true,
        invariant: "NeverEvictionRefusal",
        fields: [
          'phase = "create_refused"',
          'guest = "absent"',
          "observed = TRUE",
        ],
      },
      {
        name: "reachability",
        negative: true,
        invariant: "NeverSkipsRead",
        fields: [
          'phase = "ready"',
          'receipt = "complete"',
          'guest = "present"',
          "verified = FALSE",
          "observed = TRUE",
        ],
        alternativeWitnesses: [
          [
            'phase = "ready"',
            'receipt = "loading"',
            'guest = "present"',
            "verified = FALSE",
            "observed = TRUE",
          ],
          [
            'phase = "ready"',
            'receipt = "none"',
            'guest = "present"',
            "verified = FALSE",
            "observed = TRUE",
          ],
        ],
      },
    ],
  },
  {
    // HACK-2460. One runtime service per native home. The negative control
    // binds the socket without holding service.lock.
    name: "runtime-service",
    module: "RuntimeService",
    states: 1_006_849,
    invariant: "LockedOwner",
    fields: ["lock = 0", "svcLease = 0"],
    alternativeWitnesses: ["lock = 1", "lock = 2"].map((lock) => [
      lock,
      "svcLease = 0",
    ]),
    additionalControls: [
      {
        // The effect runs before the durable intent record: a crash after
        // the effect and a resend run it again.
        name: "effect-before-accept",
        negative: true,
        invariant: "AtMostOnce",
        ...runtimeServiceEither((me) => [
          pairOf("effects", me, "2", "0"),
          'intent = (c1 :> "none" @@ c2 :> "none")',
        ]),
      },
      {
        // A resent intent id is admitted again instead of answered.
        name: "no-dedupe",
        negative: true,
        invariant: "AtMostOnce",
        ...runtimeServiceEither((me) => [
          pairOf("effects", me, "2", "0"),
          "oneLease = NoClient",
        ]),
      },
      {
        // The one-shot fallback while a written frame is still unsure. The
        // second effect is either the one-shot start or the buffered frame's.
        name: "fallback-after-send",
        negative: true,
        invariant: "AtMostOnce",
        ...runtimeServiceEither(
          (me) => [pairOf("effects", me, "2", "0"), "svcLease = 0"],
          (me) => [pairOf("effects", me, "2", "0"), "oneLease = NoClient"]
        ),
      },
      {
        // A service of another build admits a mutation.
        name: "ignore-skew",
        negative: true,
        invariant: "SameBuild",
        fields: ["svcLease = 0", "effects = (c1 :> 0 @@ c2 :> 0)"],
      },
      {
        // One-shot inspection while a service process still holds the lock:
        // after "not done", the service reads the buffered frame and starts it.
        name: "inspect-while-held",
        negative: true,
        invariant: "ReportHonest",
        ...runtimeServiceEither((me) => [
          pairOf("report", me, '"notdone"', '"none"'),
          pairOf("world", me, '"started"', '"none"'),
        ]),
      },
      {
        // Reachability: the "outcome unknown" answer happens.
        name: "reach-unknown",
        negative: true,
        invariant: "NeverUnknown",
        fields: ["svcLease = 0", "effects = (c1 :> 0 @@ c2 :> 0)"],
      },
      {
        // Reachability: an honest "not done" after inspection happens.
        name: "reach-not-done",
        negative: true,
        invariant: "NeverNotDone",
        fields: ["lock = 0", "effects = (c1 :> 0 @@ c2 :> 0)"],
      },
      {
        // Reachability: a one-shot fallback completes and frees the lease.
        name: "reach-one-shot",
        negative: true,
        invariant: "NeverOneShotDone",
        fields: [
          "svcLease = 0",
          "oneLease = NoClient",
          'intent = (c1 :> "none" @@ c2 :> "none")',
        ],
      },
      {
        // Reachability: inspection of work that started and did not
        // complete reports "unknown".
        name: "reach-inconclusive",
        negative: true,
        invariant: "NeverInconclusive",
        ...runtimeServiceEither((me) => [
          pairOf("report", me, '"unknown"', '"none"'),
          pairOf("world", me, '"started"', '"none"'),
        ]),
      },
    ],
  },
  {
    // Opt-in Compose project sleep/wake and cleanup thaw protocol
    // (provider/graph/sleep.rs and provider/graph/startup/runtime.rs).
    name: "native-project-sleep",
    module: "ProjectSleep",
    states: 226,
    invariant: "NoStopWhilePaused",
    negativeWorkers: 1,
    fields: [
      'phase = "stopped"',
      'container = "absent"',
      "lockedOut = FALSE",
      "thawed = FALSE",
      "stoppedWhilePaused = TRUE",
    ],
    additionalControls: [
      {
        // Wake commits ready-observed without settling sleep_pending first.
        name: "no-pending-fence",
        negative: true,
        workers: 1,
        invariant: "ReadyImpliesNotPaused",
        fields: [
          'phase = "ready-observed"',
          "sleepPending = TRUE",
          "wokeOnce = TRUE",
        ],
      },
      {
        // Clearing settled sleep_pending in cleanup-intent before
        // verify_none_paused, then crashing while the container is still
        // paused, lets the next retry skip thaw_for_cleanup and stop it.
        name: "early-cleanup-clear",
        negative: true,
        workers: 1,
        invariant: "NoStopWhilePaused",
        fields: [
          'phase = "stopped"',
          "lockedOut = TRUE",
          "sleepPending = FALSE",
          "thawed = FALSE",
          "stoppedWhilePaused = TRUE",
        ],
      },
      {
        // Cleanup overrides ambiguous pending without committing
        // reconciled-cleanup-only, letting sleep/wake resume later.
        name: "no-ambiguous-lockout",
        negative: true,
        workers: 1,
        invariant: "CleanupOnlyLocksOutSleepWake",
        fields: [
          'phase = "wake-intent"',
          "lockedOut = TRUE",
          "unsafeLockoutReuse = TRUE",
        ],
      },
      {
        // Sleep/wake allowed after the foreground owner exited.
        name: "dead-owner-wake",
        negative: true,
        workers: 1,
        invariant: "DeadOwnerBlocksSleepWake",
        fields: [
          'owner = "dead"',
          'phase = "sleep-intent"',
          "unsafeDeadOwnerOp = TRUE",
        ],
      },
      {
        // Reachability: full sleep -> wake cycle returns to ready-observed.
        name: "reach-sleep-wake",
        negative: true,
        workers: 1,
        invariant: "NeverSleptAndWoke",
        fields: [
          'phase = "ready-observed"',
          'container = "running"',
          "sleptOnce = TRUE",
          "wokeOnce = TRUE",
          "thawed = FALSE",
        ],
      },
      {
        // Reachability: crash-ambiguous sleep-intent recovers cleanly via
        // reconciled-cleanup-only -> cleanup-intent -> stopped.
        name: "reach-ambiguous-cleanup",
        negative: true,
        workers: 1,
        invariant: "NeverRecoveredAmbiguousCleanup",
        fields: [
          'phase = "stopped"',
          "lockedOut = TRUE",
          "recoveredAmbiguous = TRUE",
          "stoppedWhilePaused = FALSE",
        ],
      },
      {
        // Reachability: sleeping run whose VM boot ended settles pending
        // markers and reaches stopped on the replacement boot.
        name: "reach-cross-boot-cleanup",
        negative: true,
        workers: 1,
        invariant: "NeverCrossBootCleaned",
        fields: [
          "boot = 2",
          'owner = "dead"',
          'phase = "stopped"',
          "sleptOnce = TRUE",
          "sleepPending = FALSE",
          "wakePending = FALSE",
        ],
      },
    ],
  },
  {
    name: "native-memory-reclaim",
    module: "MemoryReclaim",
    states: 1132,
    invariant: "ColdPhaseRequiresIdle",
    negativeWorkers: 1,
    fields: [
      'pool = "running"',
      "buildActive = TRUE",
      "coldCount = 1",
      'fence = "dispatched"',
      "inFlight = TRUE",
      "unsafeColdOverLive = TRUE",
    ],
    additionalControls: [
      {
        name: "poststart-cross-project",
        negative: true,
        workers: 1,
        invariant: "NoCrossProjectReclaim",
        fields: [
          'pool = "running"',
          'runA = "ready"',
          'runB = "ready"',
          "postCount = 1",
          'fence = "dispatched"',
          "inFlight = TRUE",
          "unsafeCrossProject = TRUE",
        ],
      },
      {
        name: "poststart-over-pressure",
        negative: true,
        workers: 1,
        invariant: "PostStartRespectsHeadroomAndState",
        fields: [
          'pool = "running"',
          'runA = "ready"',
          'runB = "none"',
          "guestPsiHigh = TRUE",
          "postCount = 1",
          'fence = "dispatched"',
          "inFlight = TRUE",
          "unsafePostStart = TRUE",
        ],
      },
      {
        name: "no-dispatch-fence",
        negative: true,
        workers: 1,
        invariant: "DispatchedFenceBlocksSameBoot",
        fields: [
          "boot = 1",
          'pool = "running"',
          'runA = "ready"',
          'fence = "dispatched"',
          "fenceBoot = 1",
          "inFlight = TRUE",
          "unsafeSameBootAdmit = TRUE",
        ],
      },
      {
        name: "poststart-repeats",
        negative: true,
        workers: 1,
        invariant: "PostStartAtMostOnce",
        fields: [
          'pool = "running"',
          'runA = "ready"',
          'runB = "none"',
          "postCount = 2",
          'fence = "dispatched"',
          "inFlight = TRUE",
          "unsafeRepeat = TRUE",
        ],
      },
      {
        name: "reach-cold-reclaim",
        negative: true,
        workers: 1,
        invariant: "NeverColdReclaimed",
        fields: [
          'pool = "running"',
          'runA = "none"',
          'runB = "none"',
          "coldCount = 1",
          'fence = "none"',
          "inFlight = FALSE",
          "recoveredUncertain = FALSE",
        ],
      },
      {
        name: "reach-poststart-reclaim",
        negative: true,
        workers: 1,
        invariant: "NeverPostStartReclaimed",
        fields: [
          'pool = "running"',
          'runA = "ready"',
          'runB = "none"',
          "postCount = 1",
          'fence = "none"',
          "inFlight = FALSE",
        ],
      },
      {
        name: "reach-uncertain-recovery",
        negative: true,
        workers: 1,
        invariant: "NeverRecoveredUncertainFence",
        fields: [
          "boot = 2",
          'pool = "running"',
          'fence = "none"',
          "recoveredUncertain = TRUE",
          "inFlight = FALSE",
        ],
      },
    ],
  },
];

/** A first parallel-import violation has two importers among four jobs. */
function imageBatchImportOverlap(): {
  readonly fields: WitnessFields;
  readonly alternativeWitnesses: readonly WitnessFields[];
} {
  // A failed job may have stopped before or after its archive was verified.
  const jobStates = [
    { phase: "queued", verified: false, worker: false },
    { phase: "fetch", verified: false, worker: true },
    { phase: "ready", verified: true, worker: true },
    { phase: "import", verified: true, worker: true },
    { phase: "confirmed", verified: true, worker: false },
    { phase: "failed", verified: false, worker: false },
    { phase: "failed", verified: true, worker: false },
  ] as const;
  const combinations = [1, 2, 3, 4].reduce<(typeof jobStates)[number][][]>(
    (prefixes) =>
      prefixes.flatMap((prefix) => jobStates.map((job) => [...prefix, job])),
    [[]]
  );
  const [fields, ...alternativeWitnesses] = combinations
    .filter(
      (jobs) =>
        jobs.filter(({ phase }) => phase === "import").length === 2 &&
        jobs.filter(({ worker }) => worker).length <= 3
    )
    .map((jobs) => [
      `phase = <<${jobs.map(({ phase }) => `"${phase}"`).join(", ")}>>`,
      `verified = {${jobs.flatMap(({ verified }, index) => (verified ? [index + 1] : [])).join(", ")}}`,
    ]);
  if (!fields) {
    throw new Error("Missing image batch import overlap states.");
  }
  return { fields, alternativeWitnesses };
}

/**
 * StatKeyedHash witnesses: every state in which a lookup would hit, written out
 * over the controls' finite bounds (times 0..4, contents "A"/"B"). A hit is a
 * valid entry whose key equals the current stat key; with `stale` its hash also
 * differs from the content, which is exactly a `HitIsFresh` violation.
 */
function statKeyedHits(opts: {
  readonly withCtime: boolean;
  readonly stale: boolean;
}): {
  readonly fields: WitnessFields;
  readonly alternativeWitnesses: readonly WitnessFields[];
} {
  const times = [0, 1, 2, 3, 4];
  const other = (hash: string): string => (hash === "A" ? "B" : "A");
  const [fields, ...alternativeWitnesses] = times.flatMap((mtime) =>
    (opts.withCtime ? times : [0]).flatMap((ctime) =>
      ["A", "B"].map((hash) => [
        `entry = [valid |-> TRUE, key |-> <<${mtime}, ${ctime}>>, hash |-> "${hash}"]`,
        `mtime = ${mtime}`,
        ...(opts.withCtime ? [`ctime = ${ctime}`] : []),
        ...(opts.stale ? [`content = "${other(hash)}"`] : []),
      ])
    )
  );
  if (!fields) {
    throw new Error("Missing stat-keyed hash witness states.");
  }
  return { fields, alternativeWitnesses };
}

export const runtimeModels = contracts.map((contract) => ({
  ...contract,
  verify: (result: ModelResult) =>
    verifyFiniteModelResult({ ...result, ...contract }),
  additionalControls: (contract.additionalControls ?? []).map((control) => {
    const selected = {
      ...control,
      states: control.states ?? contract.states,
      invariant: control.invariant ?? contract.invariant,
      fields: control.fields ?? contract.fields,
    };
    return {
      ...selected,
      verify: (result: ModelResult) =>
        verifyFiniteModelResult({ ...selected, ...result }),
    };
  }),
}));

/** Config names are fixed case metadata, never filesystem paths. */
export function runtimeModelControlConfig(name: string): string {
  if (!/^[a-z][a-z0-9-]{0,63}$/.test(name)) {
    throw new Error("Invalid runtime model control name.");
  }
  return `${name}.cfg`;
}

import { dlopen, FFIType } from "bun:ffi";
import { randomUUID } from "node:crypto";
import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  unlinkSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";
import { quoteShellWord } from "../../src/lib/logs.ts";
import { subprocessSignalExitStatus } from "../../src/lib/subprocess-signal.ts";
import {
  extractArchive,
  sameJson,
  verifyBundle,
  verifySignatures,
} from "./bundle.ts";
import { officialArchive } from "./download.ts";
import {
  type BundlePlatform,
  candidateVersion,
  canonical,
  compareCandidateVersions,
  composeOnly,
  DEFAULT_BUNDLE_PLATFORM,
  digest,
  exact,
  hash,
  jsonBytes,
  object,
  owned,
  privateJson,
  requireThat,
  SHA256,
  syncDirectory,
  writeFile,
} from "./integrity.ts";
import { execCandidate } from "./launch.ts";
import {
  isFreshInitializerStage,
  publishAndSync,
  publishDirectoryExclusive,
} from "./publication.ts";
import { darwinVolumeUuid } from "./volume.ts";

const JOURNAL = ".manager-upgrade.json";
const STAGE = /^\.stage-[0-9a-f]{32}$(?![\s\S])/;
/**
 * The compiled managers that have shipped, by the sha256 each release lists for
 * `hack-next-manager-darwin-arm64` in its `INSTALLER-SHA256SUMS`. `upgrade-manager`
 * replaces only these. A channel root holds a byte copy of the manager that
 * installed it, so its digest is the release's. Add each new release's manager
 * when it publishes; the prerelease upgrade gate fails until a successor accepts
 * the previous release's manager (HACK-2262). Linux managers
 * (`hack-next-manager-linux-x86_64`, `-arm64`, listed in `SHA256SUMS-linux`)
 * go in the same list from the first release that ships them.
 */
export const REVIEWED_PREDECESSORS: readonly string[] = [
  // 5.0.0-next.6 and next.7
  "ed606f521e36685d33657d91eed171cd612e6e66e3d83bdfa773a3aaeaf4fd71",
  // 5.0.0-next.8 to next.12
  "e6c667aa32bc345b3a58bc487f0c9a4a6e4fb68d2ae9a35f2bbbbf745a5a4f05",
  // 5.0.0-next.13 to next.16
  "3feb7cef0d1eff57ae54d2ee031fca2e769c9610acab3a04079b7b75cee81e3d",
  // 5.0.0-next.17
  "85bbe4f064b3277efc88a9f79c197e81950ab8881320aef1b3443b70d95b530f",
  // 5.0.0-next.18
  "90d1bc60bfd2b7eaad48dcf56ad45264f395c0ac1a8c4530e986be7fa194d4d9",
  // 5.0.0-next.19
  "ba47091559a80b2abbb246b8e86c5530b8ddb068973f5136e120d36e2003fae6",
  // 5.0.0-next.20
  "2e9183b4ce7b4c4c5659f9ae33677699e1cdc9f5553e1b668bbbe6ea6846ac7b",
  // 5.0.0-next.21
  "af7d25e2db3e5d0edf8d0e308a49db928f1bc7f138beb54b9d3b0ccae83ee423",
  // 5.0.0-next.22
  "df75f28ef2fdd892e9d17f5528171117488b426a2fe9140ac3dd9add924ae45a",
  // 5.0.0-next.23: darwin-arm64, then linux-x86_64 and linux-arm64
  "c9cc02744bf801986f8962699fe633566790cb3a6e7bfff2beb0536107a56b66",
  "e946ba95a49018b0eff8ff81161d1ccf1a086627773e62a30db53e4e94c9195b",
  "be1599a85cd4251df4a9779f2e7fa16480094ebb48ec97ca4e9dad6dd73d0094",
  // 5.0.0-next.24: darwin-arm64, then linux-x86_64 and linux-arm64
  "892c4cdf3a99e309df4b4d406f7e76e2b422b72f4dd2a47bef1f0b36dd29ee27",
  "00e6e01b05bd6f05ac32a41ab06b7309767d701653b220ede5148c2ffb66388c",
  "f52beab69e5ec62e237da74ae64a0cdef7887bcae51380ca6a0270e4b45e4d27",
  // 5.0.0-next.25: darwin-arm64, then linux-x86_64 and linux-arm64
  "dfba3ea7bfcfbeffd5de38e0d3b0818657912764cd184d949e04deec00edb153",
  "6219e16a7b2d3eb83eaa440315829c4d77fb20af0f74664d04d8491899ea6404",
  "a07bd7d5cd8cf6c0788c1ab2d9cd29d481850e73065709683d3c2c372182fbc4",
  // 5.0.0-next.26: darwin-arm64, then linux-x86_64 and linux-arm64
  "8467fe1b4ff48074ab1fd8d1ad96dcbc9f72639de9432dae59b1817fa9f97748",
  "03a03c78db05cfe0e60504e6cdbc27816398fdd310a984fa09058f037c966179",
  "3a4c3eca6e3c6df615342a3e4b39ac2dae2dd74d6b74e001595d87f7d244e4d9",
  // 5.0.0-next.27: darwin-arm64, then linux-x86_64 and linux-arm64
  "a6d93f87e701383de9341fa08aa9df1cce029f8dd44d03cac0e5b68ee6d93152",
  "22d201e99bb4d31aead14b0685c8853f38fce6167a2f5ea8940da5d44fbbe946",
  "61ec352c6dd8c09830f29bbf53e8acec262e0e0d001d2664fa64ca14cfdcc849",
  // 5.0.0-next.28: darwin-arm64, then linux-x86_64 and linux-arm64
  "90bf732b23d413df314352632b8808cc191e3681543746ce2e81ccbf0ad4d894",
  "44769f55357ca18dad0374a83fc506f9f72723c42ce5424d2fe30d39ba766901",
  "6f9c44bd3fb8c251aa8dad45105ac97609c37a6ac8ad9e1dadea58713c42c8bc",
  // 5.0.0-next.29: darwin-arm64, then linux-x86_64 and linux-arm64
  "cb5fe2ca7ce491bdd3ade6708ad39dfeea395cd182fb232d9e9d1955b24463e0",
  "9f1579c35c2f20a6a0e741ebac39e326e0c22f4f38167fa950351b7473c72220",
  "772d719cdcb048f5eb67a6a36151970962cbc2595a357f064a57991fb12099ab",
  // 5.0.0-next.30: darwin-arm64, then linux-x86_64 and linux-arm64
  "cc4d000ef2e4402a2bff0f69161fcd420fe073a5f0a576d9b4f8536af274d548",
  "06c15d82541b983be868e89e942408c4a0ebb3110d21c4e53bbdea1d902802d0",
  "9a1c16e597fcd80730cee364b6ce07da26ed0a90607583fa9ccdfb5eb2bf4192",
  // 5.0.0-next.32: darwin-arm64, then linux-x86_64 and linux-arm64 (5.0.0-next.31 was never published, HACK-2811)
  "70545c92287db32a9125f7394d9b74ea2a11c88db9c71c40761887b76f08dd80",
  "9c48a1921d04dfcaa2f34e89574f94bbacf43dfc10a9630fa3dff2f7e61e36c4",
  "67c27c4474bb4ae33d150decb4034775193edafa69e6b56249607f9c14ab86db",
  // 5.0.0-next.34: darwin-arm64, then linux-x86_64 and linux-arm64 (5.0.0-next.33 was never published)
  "7594992d32a757631497b4b6f03e1129a19ede573d67840d6761ccf8298f9c58",
  "f2ac8989e4ffca8974cf17ee752240057f79e6a085d7ea1a4bfef4595b5686a3",
  "a04ce7cc98266dbac2b4b0599b17a84868d530bd8b89f4a1f97b53c678e50986",
  // 5.0.0-next.35: darwin-arm64, then linux-x86_64 and linux-arm64
  "231153d3e6d27db12d42a1019abdeedff0a981072a571f3b5966e79d51b5f872",
  "95adb0550a8da554c13b8a676e8ea15718a7bedca7be0f522ce0ab8344770a73",
  "a11036a7742335069e24c0ec0189dc559782902d21ac22d467136efd427a0432",
  // 5.0.0-next.36: darwin-arm64, then linux-x86_64 and linux-arm64
  "8ee9fef8f8df749fae668c2fb23fa04a4d067b29e3cc43777c537bf3ed518439",
  "00b2b47405beee1d4572c98cdb2b99540c76f1c5bae15ca22585fc6ca5bd6092",
  "45e4cfd1b1d13bf321e14ad0f4a2657faa6d0a5e89b23edddca9aee20dc60c0e",
  // 5.0.0-next.37: darwin-arm64, then linux-x86_64 and linux-arm64
  "82854183ef4fa41ad4c56c563c16bb111a8c20bf9d0cd8fe7237801ec36fe74b",
  "8f8a6d8403fc502dc8582a176ae1975709fd2bcc2af7055ec1d2a3c1c1f3d8d8",
  "314aa3ba57505f37f0d836246000b2ba8706ef85e1486ced1ed211483b83e67c",
  // 5.0.0-next.38: darwin-arm64, then linux-x86_64 and linux-arm64
  "8b1d0398d5c93152e5920e278b11f367149ef9c0a88eeb6c21f89932a74b8dfb",
  "c7ee706ece6768f50279ce5737fb75309ad1906a0364fd3071bee6ed0a63827e",
  "fa4add6117cde2369f7d9ec2801c310bc7ceecdca1524c6293578dd00900e4b7",
  // 5.0.0-next.39: darwin-arm64, then linux-x86_64 and linux-arm64
  "2231b071ce6804583ae6e02f6c49ac9b4272d8172610fc529f76eb8d9421686d",
  "66c9fd9927b6d0ec63215ee608ea3dd64ddd3ea071a7d268f60a63824fc6562c",
  "0baa981fd1c2b554350e6d9abf87e09ac24c91d0c0c2c5d69891a857555e467f",
  // 5.0.0-next.40: darwin-arm64, then linux-x86_64 and linux-arm64
  "5139ff20bc65a72312dc8794ec37d9c33f8757a19104ac2d3733bffb7103c572",
  "415267f73809e67471ba17b15c901e5a524f71f73624da681ccb3a79dadfc0c5",
  "de86ebf5f644c6c8c4d6115f1cd0961c0fccb5c9476602e182fb1ac3ab2d7e55",
  // 5.0.0-next.41: darwin-arm64, then linux-x86_64 and linux-arm64
  "79658646aeaf5d2dd5a9bb2631c12d9a2c858441ad2992362f4d0d9a242d56da",
  "eec9e4455f16f41144de0be131569b6803450150b2ba5411a5c15cb387a4c775",
  "a1014c11036248ad5240c6eb45018013052db6eee306ab9c8d72fb7e100b88b6",
];
export const launcherBytes = () =>
  Buffer.from(
    '#!/bin/sh\nset -eu\nroot=$(CDPATH= cd -P "$(dirname "$0")/.." && pwd -P)\nif [ "${1-}" = --manager ]; then shift; exec "$root/manager" --root "$root" "$@"; fi\nexec "$root/manager" --root "$root" run -- "$@"\n'
  );
const nonce = () => randomUUID().replaceAll("-", "");
/** Setup inspection consumes no project credentials or ambient native selectors. */
function childSetupInspectionEnvironment(): NodeJS.ProcessEnv {
  const environment: NodeJS.ProcessEnv = {};
  for (const name of ["PATH", "HOME", "TMPDIR", "USER", "LOGNAME"]) {
    environment[name] = process.env[name];
  }
  return environment;
}
function lexists(path: string) {
  try {
    lstatSync(path);
    return true;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      return false;
    }
    throw error;
  }
}
function atomicFile(
  path: string,
  bytes: Uint8Array,
  mode = 0o600,
  checkpoint?: (point: string) => void
) {
  const temporary = join(
    dirname(path),
    `${mode === 0o500 ? ".manager" : ".selection"}-${nonce()}`
  );
  try {
    writeFile(temporary, bytes, mode);
    publishAndSync(
      path,
      () => renameSync(temporary, path),
      () => {
        checkpoint?.(`sync:${basename(path)}`);
        syncDirectory(dirname(path));
      }
    );
  } finally {
    try {
      if (lexists(temporary)) {
        unlinkSync(temporary);
      }
    } catch {
      /* Preserve the publication failure and any leftover for inspection. */
    }
  }
}
function atomicJson(
  path: string,
  value: unknown,
  checkpoint?: (point: string) => void
) {
  atomicFile(path, jsonBytes(value), 0o600, checkpoint);
}
/** A legacy/owning version has just its receipt hash. Shared releases also keep
 * the original owner in the selection, so reinstalling a missing bundle can
 * recover its binding before that bundle's receipt is available again. */
type InstalledReceipt = string | { sha256: string; home_owner: string };

function receiptHash(entry: InstalledReceipt): string {
  return typeof entry === "string" ? entry : entry.sha256;
}

function readInstalledReceipt(
  value: unknown,
  version: string
): InstalledReceipt {
  if (typeof value === "string") {
    requireThat(SHA256.test(value), "Malformed receipt hash.");
    return value;
  }
  const entry = object(value);
  exact(entry, ["sha256", "home_owner"]);
  requireThat(
    typeof entry.sha256 === "string" && SHA256.test(entry.sha256),
    "Malformed receipt hash."
  );
  requireThat(
    typeof entry.home_owner === "string" &&
      compareCandidateVersions(entry.home_owner, version) < 0,
    "Invalid native home owner."
  );
  return { sha256: entry.sha256, home_owner: entry.home_owner };
}

interface VerifiedVersion {
  readonly directory: string;
  readonly checksum: string;
  readonly hasVmm: boolean;
}

interface DirectInspector {
  readonly directory: string;
  readonly workers: readonly string[];
}

interface State {
  schema: string;
  installed: Record<string, InstalledReceipt>;
  selected: string | null;
  previous: string | null;
}
interface ManagerRequest {
  command: string;
  version?: string;
}
interface Hooks {
  volumeUuid?: typeof darwinVolumeUuid;
  device?: (path: string) => number;
  signatures?: (bundle: string) => void;
  quiescence?: (directory: string, environment: NodeJS.ProcessEnv) => void;
  predecessors?: readonly string[];
  checkpoint?: (point: string) => void;
}
/**
 * The private directories a version keeps beside its bundle. A Compose-only
 * Linux version keeps none: Compose runs use the caller's own Hack home.
 */
function versionHomes(platform: BundlePlatform): string[] {
  return composeOnly(platform) ? [] : ["native-home", "cli-home"];
}
/** The refusal for a native selection on a Compose-only Linux channel. */
export const COMPOSE_ONLY_NATIVE_REFUSAL =
  "This is a Compose-only Linux candidate; the native backend is Apple Silicon macOS only. Unset HACK_RUNTIME_BACKEND (or set it to compose).";
const VOLUME_SCHEMA = "hack.prerelease-install/v3";
const DEVICE_SCHEMA = "hack.prerelease-install/v2";
const UUID_HEX = /^[a-f0-9]{32}$/;

export const MOVED_ROOT_MESSAGE =
  "The channel volume or directory identity changed. This can happen after copying or restoring a channel, building it into an image, or renumbering a device on a legacy install. Keep the original root intact. Install hack-next at run time into a fresh --root.";

// Capabilities belong to the verified bundle, not the manager's version.
function launcherFeatures(directory: string) {
  const selection = "#!/bin/sh\n# hack-candidate-selection-v1\n";
  const lease = `${selection}# hack-candidate-lease-v1\n`;
  const header = Buffer.alloc(lease.length);
  const fd = openSync(
    join(directory, "bundle/hack-v5"),
    constants.O_RDONLY | constants.O_NOFOLLOW
  );
  try {
    const text = header.toString("utf8", 0, readSync(fd, header));
    return { selection: text.startsWith(selection), lease: text === lease };
  } finally {
    closeSync(fd);
  }
}

/** One owner for receipts, retained bytes and atomic selection. Hooks are fixture-only injection. */
export class Channel {
  // Within one validation the kernel device still proves that the homes
  // are on the checked root's mount. Only the UUID survives a reboot.
  private volume?: { uuid: string; device: number };

  private device(path: string, info: ReturnType<typeof owned>) {
    return this.hooks.device?.(path) ?? info.dev;
  }

  private volumeUuid(path: string, info: ReturnType<typeof owned>) {
    const uuid = (this.hooks.volumeUuid ?? darwinVolumeUuid)(path, info);
    requireThat(
      UUID_HEX.test(uuid) && uuid !== "0".repeat(32),
      "Invalid channel volume UUID."
    );
    return uuid;
  }

  private readMarker(root: string, info: ReturnType<typeof owned>) {
    const marker = privateJson(this.path(".channel.json"));
    const stable = marker.schema === VOLUME_SCHEMA;
    exact(marker, [
      "schema",
      "root",
      "uid",
      stable ? "volume_uuid" : "device",
      "inode",
      "manager_sha256",
      "launcher_sha256",
    ]);
    requireThat(
      (stable || marker.schema === DEVICE_SCHEMA) &&
        marker.root === root &&
        marker.uid === process.getuid?.() &&
        typeof marker.manager_sha256 === "string" &&
        SHA256.test(marker.manager_sha256) &&
        typeof marker.launcher_sha256 === "string" &&
        SHA256.test(marker.launcher_sha256),
      "Foreign or malformed installation receipt; use a separate --root."
    );
    const device = this.device(this.root, info);
    const uuid = stable ? this.volumeUuid(this.root, info) : undefined;
    requireThat(
      marker.inode === info.ino &&
        (stable ? marker.volume_uuid === uuid : marker.device === device),
      MOVED_ROOT_MESSAGE
    );
    this.volume = uuid ? { uuid, device } : undefined;
    return marker;
  }

  private homeIdentity(path: string) {
    const info = owned(path, true, 0o700);
    const device = this.device(path, info);
    if (!this.volume) {
      return { device, inode: info.ino };
    }
    requireThat(
      this.volume.device === device,
      "Candidate home is on a different volume."
    );
    return { volume_uuid: this.volume.uuid, inode: info.ino };
  }

  readonly root: string;
  readonly source: string;
  /**
   * The bundle kind this channel installs and runs: the host's, as the
   * compiled manager passes it. The default keeps the macOS contract for
   * callers that do not choose.
   */
  readonly platform: BundlePlatform;
  /**
   * What the validation inside `lock()` verified, per version: the directory
   * and the receipt checksum it was verified against. An entry lets one
   * launch skip a repeat of the same verification. It is dropped when the
   * lock is released and by every later `validate()`, which each command
   * that changes the channel starts with, and `run()` uses it only while the
   * checksum is still the one in `state`. Validations outside `lock()` never
   * fill it.
   */
  private lockVerified: Map<string, VerifiedVersion> | null = null;
  private releaseSelectionLock: (() => void) | null = null;
  private launchLease: number | undefined;
  state: State = {
    schema: "hack.prerelease-selection/v1",
    installed: {},
    selected: null,
    previous: null,
  };
  private readonly hooks: Hooks;
  private readonly request?: ManagerRequest;
  private missing = new Set<string>();
  private missingSelectedOwner?: string;
  constructor(
    root: string,
    source: string,
    hooks: Hooks = {},
    platform: BundlePlatform = DEFAULT_BUNDLE_PLATFORM,
    request?: ManagerRequest
  ) {
    this.root = canonical(root);
    this.source = canonical(source);
    this.hooks = hooks;
    this.request = request;
    this.platform = platform;
  }
  private path(name: string) {
    return join(this.root, name);
  }
  private signatures(bundle: string) {
    if (this.hooks.signatures) {
      this.hooks.signatures(bundle);
      return;
    }
    verifySignatures(bundle, this.platform);
  }
  private refuseLegacy() {
    if (
      lexists(this.path("manager.py")) ||
      (lexists(this.path(".channel.json")) &&
        privateJson(this.path(".channel.json")).schema ===
          "hack.prerelease-install/v1")
    ) {
      throw new Error(
        "Python/v1 installation is preserved unchanged; use an explicit separate --root. This manager cannot migrate or recover a Python manager journal."
      );
    }
  }
  /** Unlocked admission reads identity/owned structure only; receipts and payload hashes require lock(). */
  private initializationPreflight() {
    const info = owned(this.root, true, 0o700);
    this.refuseLegacy();
    this.readMarker(this.root, info);
    owned(this.path("manager"), false, 0o500);
    owned(this.path("bin"), true, 0o700);
    owned(this.path("bin/hack-next"), false, 0o755);
    owned(this.path("versions"), true, 0o700);
    owned(this.path(".manager.lock"), false, 0o600);
  }
  /** Only called after a confirmed competing winner; failures/crashes never enter this path. */
  private removeFreshLoser(stage: string, created: ReturnType<typeof owned>) {
    this.hooks.checkpoint?.("init-loser");
    let observed: ReturnType<typeof lstatSync>;
    try {
      observed = lstatSync(stage);
    } catch (error) {
      throw new Error(
        `Losing initializer stage was not removed: its identity is unavailable at ${stage}. No other stage was touched.`,
        { cause: error }
      );
    }
    requireThat(
      isFreshInitializerStage(created, observed, process.getuid?.()),
      `Losing initializer stage retained because its type, ownership, mode or identity changed: ${stage}`
    );
    try {
      publishAndSync(
        stage,
        () => rmSync(stage, { recursive: true }),
        () => syncDirectory(dirname(stage))
      );
    } catch (error) {
      throw new Error(
        `Losing initializer cleanup did not establish complete durable removal at ${stage}; inspect the remaining stage. No other stage was touched.`,
        { cause: error }
      );
    }
  }
  /** Publish a complete private sibling once, never replace/adopt an existing root.
   * Crashes before rename retain inert sibling stages; retries do not delete or adopt them.
   * Crashes after rename expose a complete channel. The parent must be owned, canonical,
   * and on a filesystem supporting atomic no-replace directory rename and directory fsync.
   */
  initialize() {
    if (lexists(this.root)) {
      owned(this.root, true, 0o700);
      this.refuseLegacy();
      requireThat(
        lexists(this.path(".channel.json")),
        "Refusing to adopt an existing installation root, including an empty or incomplete root; use a separate --root."
      );
      this.initializationPreflight();
      return;
    }
    const parent = dirname(this.root);
    owned(parent, true);
    owned(this.source);
    const stage = join(parent, `.${basename(this.root)}.init-${nonce()}`);
    mkdirSync(stage, { mode: 0o700 });
    const created = owned(stage, true, 0o700);
    const path = (name: string) => join(stage, name);
    this.hooks.checkpoint?.("init-stage");
    mkdirSync(path("bin"), { mode: 0o700 });
    mkdirSync(path("versions"), { mode: 0o700 });
    writeFile(path("manager"), readFileSync(this.source), 0o500);
    this.hooks.checkpoint?.("init-manager");
    writeFile(path("bin/hack-next"), launcherBytes(), 0o755);
    this.hooks.checkpoint?.("init-launcher");
    const marker = {
      ...(this.hooks.volumeUuid ||
      (process.platform === "darwin" && !composeOnly(this.platform))
        ? {
            schema: VOLUME_SCHEMA,
            volume_uuid: this.volumeUuid(stage, created),
          }
        : { schema: DEVICE_SCHEMA, device: this.device(stage, created) }),
      root: this.root,
      uid: process.getuid?.(),
      inode: created.ino,
      manager_sha256: digest(path("manager")),
      launcher_sha256: digest(path("bin/hack-next")),
    };
    writeFile(path(".channel.json"), jsonBytes(marker));
    this.hooks.checkpoint?.("init-channel");
    writeFile(path(".selection.json"), jsonBytes(this.state));
    this.hooks.checkpoint?.("init-selection");
    writeFile(path(".manager.lock"), Buffer.alloc(0));
    this.hooks.checkpoint?.("init-lock");
    syncDirectory(path("bin"));
    syncDirectory(path("versions"));
    syncDirectory(stage);
    syncDirectory(parent);
    requireThat(
      sameJson(privateJson(path(".channel.json")), marker) &&
        sameJson(privateJson(path(".selection.json")), this.state) &&
        digest(path("manager")) === digest(this.source) &&
        digest(path("bin/hack-next")) === marker.launcher_sha256,
      "Initialization stage changed."
    );
    this.hooks.checkpoint?.("init-ready");
    const current = owned(stage, true, 0o700);
    requireThat(
      current.dev === created.dev && current.ino === created.ino,
      "Initialization stage identity changed."
    );
    const published = publishDirectoryExclusive(stage, this.root);
    if (!published) {
      // A competing initializer won. Preflight only; authoritative validation follows kernel locking.
      requireThat(
        lexists(this.root),
        `Atomic no-replace initialization failed; preserved stage: ${stage}`
      );
      owned(this.root, true, 0o700);
      this.refuseLegacy();
      requireThat(
        lexists(this.path(".channel.json")),
        `A competing existing/foreign root was not adopted; use a separate --root. Preserved stage: ${stage}`
      );
      this.initializationPreflight();
      this.removeFreshLoser(stage, created);
      return;
    }
    publishAndSync(
      this.root,
      () => {
        /* The exclusive rename above has already published the complete root. */
      },
      () => {
        this.hooks.checkpoint?.("init-published");
        syncDirectory(parent);
      }
    );
    this.initializationPreflight();
  }
  /** Never replace lock inodes. Old launchers keep the original lifetime
   * lease; online writers share it and serialize publication separately.
   * Destructive operations still exclude every launcher, including predecessors.
   */
  private fileLock({
    name,
    shared,
    wait = false,
  }: {
    readonly name: ".manager.lock" | "versions" | "bin";
    readonly shared: boolean;
    readonly wait?: boolean;
  }) {
    const path = this.path(name);
    // Existing directory inodes preserve the predecessor's strict root allowlist,
    // even when a foreign manager only inspects the channel or refuses takeover.
    const directory = name !== ".manager.lock";
    const mode = directory ? 0o700 : 0o600;
    const before = owned(path, directory, mode);
    const library = dlopen(
      process.platform === "darwin"
        ? "/usr/lib/libSystem.B.dylib"
        : "libc.so.6",
      { flock: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 } }
    );
    let fd: number;
    try {
      fd = openSync(
        path,
        constants.O_NOFOLLOW |
          (directory
            ? constants.O_RDONLY | constants.O_DIRECTORY
            : constants.O_RDWR)
      );
    } catch (error) {
      library.close();
      throw error;
    }
    try {
      requireThat(
        library.symbols.flock(fd, (shared ? 1 : 2) | (wait ? 0 : 4)) === 0,
        name === ".manager.lock"
          ? "Another candidate manager or launcher is active."
          : "Another candidate manager is publishing a selection; retry after it finishes."
      );
      const after = owned(path, directory, mode);
      const opened = fstatSync(fd);
      requireThat(
        before.dev === after.dev &&
          before.ino === after.ino &&
          after.dev === opened.dev &&
          after.ino === opened.ino,
        "Manager lock changed."
      );
    } catch (error) {
      closeSync(fd);
      library.close();
      throw error;
    }
    if (name === ".manager.lock" && shared && this.request?.command === "run") {
      this.launchLease = fd;
    }
    return () => {
      if (this.launchLease === fd) {
        this.launchLease = undefined;
      }
      closeSync(fd);
      library.close();
    };
  }
  /** A launch holds selection coordination only through validation and spawn.
   * Its lifetime lease protects retained executables/homes from destructive work.
   * Online installs/upgrades never modify those bytes or run runtime commands.
   */
  lock(shared = false, managerUpgrade = false, receiptRoot = this.root) {
    owned(this.root, true, 0o700);
    this.refuseLegacy();
    const publishing = ["install", "upgrade", "upgrade-manager"].includes(
      this.request?.command ?? ""
    );
    const online = shared || publishing || this.request?.command === "status";
    const releaseLifetime = this.fileLock({
      name: ".manager.lock",
      shared: online,
    });
    let releaseSelection: (() => void) | null = null;
    let releasePublication: (() => void) | null = null;
    try {
      if (publishing) {
        releasePublication = this.fileLock({
          name: "versions",
          shared: false,
        });
      }
      releaseSelection = this.fileLock({
        name: "bin",
        shared: shared || this.request?.command === "status",
        wait: true,
      });
      this.releaseSelectionLock = () => {
        releaseSelection?.();
        releaseSelection = null;
        this.releaseSelectionLock = null;
      };
      this.lockVerified = this.validate(managerUpgrade, receiptRoot);
      const retained = [...this.missing].filter(
        (v) => v !== this.state.selected
      );
      if (retained.length) {
        console.error(
          `hack-next: Missing retained version folders: ${retained.join(", ")}. Dropping them on the next selection write.`
        );
      }
    } catch (error) {
      this.releaseSelectionLock?.();
      releasePublication?.();
      releaseLifetime();
      throw error;
    }
    let released = false;
    return () => {
      if (released) {
        return;
      }
      released = true;
      this.lockVerified = null;
      this.releaseSelectionLock?.();
      releasePublication?.();
      releaseLifetime();
    };
  }
  private acquireSelectionSnapshot() {
    if (this.releaseSelectionLock) {
      return;
    }
    const release = this.fileLock({ name: "bin", shared: false, wait: true });
    this.releaseSelectionLock = () => {
      release();
      this.releaseSelectionLock = null;
    };
  }
  /** receiptRoot differs only while validating an uninstalled retained sibling. */
  validate(managerUpgrade = false, receiptRoot = this.root) {
    // Whatever an earlier validation verified may be about to change.
    this.lockVerified = null;
    const info = owned(this.root, true, 0o700);
    this.refuseLegacy();
    const pending = lexists(this.path(JOURNAL));
    requireThat(
      !pending || managerUpgrade,
      "Manager upgrade is pending; rerun upgrade-manager with the same reviewed installer."
    );
    const transition = pending ? this.readManagerUpgrade() : undefined;
    const marker = this.readMarker(receiptRoot, info);
    owned(this.path("manager"), false, 0o500);
    owned(this.path("bin"), true, 0o700);
    owned(this.path("bin/hack-next"), false, 0o755);
    const managerHash = digest(this.path("manager"));
    requireThat(
      (managerHash === marker.manager_sha256 ||
        (transition &&
          managerHash === transition.to_sha256 &&
          marker.manager_sha256 === transition.from_sha256)) &&
        digest(this.path("bin/hack-next")) === marker.launcher_sha256,
      "Installation manager or launcher changed."
    );
    requireThat(
      sameJson(readdirSync(this.path("bin")), ["hack-next"]),
      "Foreign launcher entry."
    );
    owned(this.path("versions"), true, 0o700);
    const state = privateJson(this.path(".selection.json"));
    exact(state, ["schema", "installed", "selected", "previous"]);
    requireThat(
      state.schema === "hack.prerelease-selection/v1" ||
        state.schema === "hack.prerelease-selection/v2",
      "Malformed selection receipt."
    );
    const installed = object(state.installed);
    requireThat(
      Object.keys(installed).length <= 256,
      "Too many candidate versions."
    );
    const validated: Record<string, InstalledReceipt> = Object.create(null);
    const verified = new Map<string, VerifiedVersion>();
    const present = new Set(readdirSync(this.path("versions")));
    const missing = new Set<string>();
    let missingSelectedOwner: string | undefined;
    for (const [version, value] of Object.entries(installed)) {
      candidateVersion(version);
      requireThat(
        typeof value === "string" ||
          state.schema === "hack.prerelease-selection/v2",
        "Malformed selection receipt."
      );
      const entry = readInstalledReceipt(value, version);
      const owner = typeof entry === "string" ? version : entry.home_owner;
      if (
        typeof entry !== "string" &&
        (present.has(version) || state.selected === version)
      ) {
        requireThat(
          !composeOnly(this.platform) &&
            typeof installed[owner] === "string" &&
            present.has(owner),
          `Native data belongs to retained version ${owner}. Restore its original version directory before continuing.`
        );
      }
      if (!present.has(version)) {
        missing.add(version);
        if (version === state.selected && typeof entry !== "string") {
          missingSelectedOwner = owner;
        }
        continue;
      }
      const checksum = receiptHash(entry);
      verified.set(version, this.verifyVersion(version, checksum, owner));
      validated[version] = entry;
    }
    for (const key of ["selected", "previous"]) {
      requireThat(
        state[key] === null ||
          (typeof state[key] === "string" &&
            Object.hasOwn(installed, state[key])),
        "Unknown selected or previous candidate."
      );
    }
    requireThat(
      state.selected === null || state.selected !== state.previous,
      "Malformed candidate history."
    );
    for (const version of present) {
      if (Object.hasOwn(validated, version)) {
        continue;
      }
      candidateVersion(version);
      // An interrupted rename remains unselected, retained and independently validated.
      const receipt = this.path(`versions/${version}/.receipt.json`);
      privateJson(receipt);
      this.verifyVersion(version, digest(receipt));
    }
    const allowed = [
      ".channel.json",
      ".selection.json",
      ".manager.lock",
      "manager",
      "bin",
      "versions",
      ...(transition ? [JOURNAL] : []),
    ];
    for (const name of readdirSync(this.root)) {
      if (allowed.includes(name)) {
        continue;
      }
      if (STAGE.test(name)) {
        owned(this.path(name), true, 0o700);
        continue;
      }
      // A crash while preparing executable replacement may retain an inert partial file.
      // It is never adopted or executed; the journal's validated stage drives recovery.
      if (/^\.manager-[0-9a-f]{32}$(?![\s\S])/.test(name)) {
        owned(this.path(name), false, 0o500);
        continue;
      }
      if (/^\.selection-[0-9a-f]{32}$(?![\s\S])/.test(name)) {
        owned(this.path(name), false, 0o600);
        continue;
      }
      throw new Error(`Foreign installation entry: ${name}`);
    }
    const selected = state.selected as string | null;
    const previous = state.previous as string | null;
    const retainedPrevious =
      previous !== null && verified.has(previous) ? previous : null;
    if (selected !== null && missing.has(selected)) {
      this.requireSelectionRepair(selected, retainedPrevious);
    }
    this.missing = missing;
    this.missingSelectedOwner = missingSelectedOwner;
    this.state = {
      schema: state.schema,
      installed: validated,
      selected,
      previous: retainedPrevious,
    };
    return verified;
  }
  private requireSelectionRepair(
    selected: string,
    retainedPrevious: string | null
  ) {
    const request = this.request;
    const launcher = quoteShellWord(this.path("bin/hack-next"));
    requireThat(
      (request?.command === "install" && request.version === selected) ||
        (request?.command === "rollback" &&
          retainedPrevious !== null &&
          (request.version === undefined ||
            request.version === retainedPrevious)) ||
        request?.command === "upgrade-manager",
      `Selected version ${selected} is missing. Reinstall it with ${launcher} --manager install --version ${selected}` +
        (retainedPrevious
          ? ` or return to ${retainedPrevious} with ${launcher} --manager rollback`
          : "") +
        "."
    );
  }
  verifyVersion(version: string, checksum: string, expectedOwner?: string) {
    const directory = this.path(`versions/${version}`);
    owned(directory, true, 0o700);
    const entries = readdirSync(directory).sort();
    requireThat(
      entries.includes(".receipt.json"),
      "Incomplete or foreign version installation."
    );
    const path = join(directory, ".receipt.json");
    const receipt = privateJson(path);
    const shared = receipt.schema === "hack.prerelease-version/v2";
    const owner = shared ? receipt.home_owner : version;
    requireThat(
      typeof owner === "string" &&
        (!shared ||
          (!composeOnly(this.platform) &&
            compareCandidateVersions(owner, version) < 0)) &&
        (expectedOwner === undefined || expectedOwner === owner),
      "Candidate native home owner changed."
    );
    const homeDirectory = this.path(`versions/${owner}`);
    owned(homeDirectory, true, 0o700);
    requireThat(
      sameJson(
        entries,
        [
          "bundle",
          ...(shared ? [] : versionHomes(this.platform)),
          ".receipt.json",
        ].sort()
      ),
      "Incomplete or foreign version installation."
    );
    requireThat(
      digest(path) === checksum,
      "Candidate installation receipt changed."
    );
    exact(receipt, [
      "schema",
      "metadata",
      "archive_sha256",
      "checksums",
      "homes",
      ...(shared ? ["home_owner"] : []),
    ]);
    requireThat(
      (shared || receipt.schema === "hack.prerelease-version/v1") &&
        typeof receipt.archive_sha256 === "string" &&
        SHA256.test(receipt.archive_sha256),
      "Malformed version receipt."
    );
    const verified = verifyBundle(
      join(directory, "bundle"),
      version,
      this.platform
    );
    requireThat(
      sameJson(receipt.metadata, verified.identity) &&
        sameJson(receipt.checksums, verified.manifest),
      "Candidate identity or checksum receipt changed."
    );
    const homes = object(receipt.homes);
    exact(homes, versionHomes(this.platform));
    for (const name of versionHomes(this.platform)) {
      requireThat(
        sameJson(homes[name], this.homeIdentity(join(homeDirectory, name))),
        "Candidate home identity changed."
      );
    }
    return {
      directory,
      checksum,
      hasVmm: Object.hasOwn(verified.manifest, "hack-vmm"),
    };
  }
  private homeOwner(version: string): string {
    const entry = this.state.installed[version];
    return entry && typeof entry !== "string" ? entry.home_owner : version;
  }
  nativeHome(version: string): string {
    return this.path(`versions/${this.homeOwner(version)}/native-home`);
  }
  environment(version: string, backend = "native"): NodeJS.ProcessEnv {
    const environment: NodeJS.ProcessEnv = {
      ...process.env,
      HACK_CANDIDATE_ENTRYPOINT: "hack-next",
    };
    for (const key of [
      "HACK_CANDIDATE_DEFAULT",
      "HACK_CANDIDATE_CLI_HOME",
      "HACK_CANDIDATE_NATIVE_HOME",
    ]) {
      Reflect.deleteProperty(environment, key);
    }
    if (backend === "select") {
      // Preserve the caller's config and registry for engine selection. Only
      // the CLI that owns this invocation can commit to one of the two homes.
      return {
        ...environment,
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_CANDIDATE_DEFAULT: "native",
        HACK_CANDIDATE_CLI_HOME: this.path(
          `versions/${this.homeOwner(version)}/cli-home`
        ),
        HACK_CANDIDATE_NATIVE_HOME: this.nativeHome(version),
        HACK_NATIVE_BINARY: this.path(`versions/${version}/bundle/hack-native`),
      };
    }
    if (backend === "compose") {
      Reflect.deleteProperty(environment, "HACK_NATIVE_BINARY");
      Reflect.deleteProperty(environment, "HACK_NATIVE_HOME");
      environment.HACK_RUNTIME_BACKEND = "compose";
      return environment;
    }
    Reflect.deleteProperty(environment, "HACK_GLOBAL_CONFIG_PATH");
    const selectedHome = this.nativeHome(version);
    return {
      ...environment,
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: this.path(`versions/${version}/bundle/hack-native`),
      HACK_NATIVE_HOME: selectedHome,
      HACK_HOME: this.path(`versions/${this.homeOwner(version)}/cli-home`),
    };
  }
  requireQuiescent(
    version: string | null,
    managerUpgrade = false,
    directInspector?: string
  ) {
    if (version === null) {
      return;
    }
    const verified = this.validate(managerUpgrade);
    const entry = this.state.installed[version];
    requireThat(entry, "Unknown candidate version.");
    const { directory } = this.verifyVersion(
      version,
      receiptHash(entry),
      this.homeOwner(version)
    );
    this.signatures(join(directory, "bundle"));
    if (this.hooks.quiescence) {
      this.hooks.quiescence(directory, this.environment(version));
      return;
    }
    // A Compose-only version owns no runtime and no home: its projects run in
    // the caller's Docker engine and Hack home, which a selection change does
    // not touch. Destructive operations still hold the exclusive lifetime lock.
    if (composeOnly(this.platform)) {
      return;
    }
    // validate() checked every installed payload against its receipt. Check the
    // peer's signature before executing it, just as we do for this version.
    let inspector: DirectInspector | undefined;
    if (directInspector) {
      const peer = verified.get(directInspector);
      const home = this.nativeHome(version);
      requireThat(
        peer && this.nativeHome(directInspector) === home,
        "The Direct inspector must share the selected home."
      );
      if (peer.directory !== directory) {
        this.signatures(join(peer.directory, "bundle"));
      }
      if (peer.hasVmm) {
        // Retained versions can predate Direct. Omit only payloads whose
        // verified manifest contains no worker. A missing listed file fails validation.
        const workers = this.newestVersions()
          .filter((v) => this.nativeHome(v) === home && verified.get(v)?.hasVmm)
          .map((v) => this.path(`versions/${v}/bundle/hack-vmm`));
        inspector = { directory: peer.directory, workers };
      }
    }
    for (const action of ["status", "down", "status"]) {
      const result = Bun.spawnSync(
        [
          join(directory, "bundle/hack-native"),
          "--candidate-root",
          this.nativeHome(version),
          "runtime",
          action,
          "--json",
        ],
        {
          env: childSetupInspectionEnvironment(),
          stdin: "ignore",
          stdout: "pipe",
          stderr: "ignore",
          timeout: 30_000,
          maxBuffer: 1024 * 1024,
        }
      );
      requireThat(
        result.exitCode === 0 && result.stdout.length <= 1024 * 1024,
        "Candidate quiescence check failed; failure never means idle."
      );
      const status = parseJsonStatus(result.stdout);
      requireThat(
        (status.phase === "uninitialized" || status.phase === "stopped") &&
          status.process_alive === false,
        "Candidate runtime is active or ambiguous; selection preserved."
      );
      if (status.phase === "uninitialized") {
        this.requireUninitializedHome(
          directory,
          this.nativeHome(version),
          inspector
        );
      }
      this.validate(managerUpgrade);
    }
  }
  /** An unused pool is consistent with either setup alone or Direct VMs.
   * Never infer project inactivity from the pool's phase.
   */
  private requireUninitializedHome(
    directory: string,
    home: string,
    directInspector?: DirectInspector
  ) {
    if (readdirSync(home).length === 0) {
      return;
    }
    const result = Bun.spawnSync(
      [
        join(directory, "bundle/hack-native"),
        "--candidate-root",
        home,
        "runtime",
        "setup",
        "inspect",
        "--json",
        "--quiescence",
      ],
      {
        env: childSetupInspectionEnvironment(),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "ignore",
        timeout: 30_000,
        maxBuffer: 1024 * 1024,
      }
    );
    requireThat(
      result.exitCode === 0 && result.stdout.length <= 1024 * 1024,
      "Uninitialized home could not be inspected; selection preserved."
    );
    let inspection: unknown;
    try {
      inspection = JSON.parse(result.stdout.toString());
    } catch {
      throw new Error(
        "Malformed native setup inspection; selection preserved."
      );
    }
    const report = object(inspection);
    if (
      directInspector &&
      report.protocol_version === 1 &&
      report.setup_only === false &&
      report.direct_projects === true &&
      report.supported_host === true &&
      (report.state === "ready" || report.state === "partial_resumable") &&
      lexists(join(home, ".hack-local/direct/projects"))
    ) {
      this.requireIdleDirect(home, directInspector);
      return;
    }
    requireThat(
      report.protocol_version === 1 && report.setup_only === true,
      "Uninitialized home contains runtime or unknown state; inspect it through its owning CLI."
    );
  }
  /** During a same-home switch the old executor can recognize Direct but
   * cannot attest to a stopped inventory. Use the newer verified peer for
   * that proof only. Both executors must still pass every pool check.
   */
  private requireIdleDirect(
    home: string,
    { directory, workers }: DirectInspector
  ) {
    const result = Bun.spawnSync(
      [
        join(directory, "bundle/hack-native"),
        "--candidate-root",
        home,
        "direct-vmm",
        "inspect-idle",
        "--json",
      ],
      {
        env: childSetupInspectionEnvironment(),
        stdin: Buffer.from(JSON.stringify(workers)),
        stdout: "pipe",
        stderr: "ignore",
        timeout: 30_000,
        maxBuffer: 1024 * 1024,
      }
    );
    const refusal =
      "Cannot verify that all Direct projects stopped. Keep the native home intact. Check the retained manager and both CLI versions before retrying.";
    requireThat(
      result.exitCode === 0 && result.stdout.length <= 1024 * 1024,
      refusal
    );
    let value: unknown;
    try {
      value = JSON.parse(result.stdout.toString());
    } catch {
      throw new Error(refusal);
    }
    const proof = object(value);
    requireThat(
      proof.protocol_version === 1 &&
        proof.home === home &&
        proof.direct_idle === true,
      refusal
    );
  }
  private presentSelection() {
    const { selected } = this.state;
    return selected !== null && this.missing.has(selected) ? null : selected;
  }
  /** If the selected bundle is missing, another installed executor must still
   * establish quiescence for its retained home before repair or rollback. */
  private selectedExecutor(): string | null {
    if (!this.missingSelectedOwner) {
      return this.presentSelection();
    }
    const executor = this.newestVersions().find(
      (version) => this.homeOwner(version) === this.missingSelectedOwner
    );
    requireThat(executor, "Missing native home owner.");
    return executor;
  }
  select(version: string | null) {
    const current = this.presentSelection();
    // Only a switch between two present versions of the same home may
    // use Direct evidence. Never apply it to uninstall, deselection or repair.
    const inspector =
      current &&
      version &&
      current !== version &&
      Object.hasOwn(this.state.installed, version) &&
      this.nativeHome(current) === this.nativeHome(version)
        ? [current, version].sort(compareCandidateVersions)[1]
        : undefined;
    this.requireQuiescent(this.selectedExecutor(), false, inspector);
    if (version !== null) {
      this.requireQuiescent(version, false, inspector);
    }
    this.validate();
    requireThat(
      current === this.presentSelection(),
      "Selected version changed during quiescence checks."
    );
    requireThat(
      version === null || Object.hasOwn(this.state.installed, version),
      "Unknown candidate version."
    );
    const state = { ...this.state };
    if (version !== state.selected) {
      state.previous = current;
      state.selected = version;
    }
    atomicJson(this.path(".selection.json"), state, this.hooks.checkpoint);
    this.state = state;
  }
  private newestVersions(): string[] {
    return Object.keys(this.state.installed).sort((a, b) =>
      compareCandidateVersions(b, a)
    );
  }
  /** A shared home may have moved to a newer provider pin. Inspect it with
   * the selected executor (or the last selected one after deselection). */
  private requireAllQuiescent() {
    const seen = new Set<string>();
    for (const version of [
      this.selectedExecutor(),
      this.state.previous,
      ...this.newestVersions(),
    ]) {
      if (version === null || seen.has(this.homeOwner(version))) {
        continue;
      }
      this.requireQuiescent(version);
      seen.add(this.homeOwner(version));
    }
  }
  /** Read-only by default; applying retains the complete channel and user homes for rollback. */
  uninstall(apply = false) {
    this.validate();
    const backup = join(
      dirname(this.root),
      `.${basename(this.root)}.uninstalled-${nonce()}`
    );
    const info = owned(this.root, true, 0o700);
    const plan = {
      ...(this.volume
        ? {
            schema: "hack.prerelease-uninstall/v2",
            volume_uuid: this.volume.uuid,
          }
        : { schema: "hack.prerelease-uninstall/v1", device: info.dev }),
      from: this.root,
      to: backup,
      inode: info.ino,
      manager_sha256: digest(this.path("manager")),
      versions: Object.keys(this.state.installed).sort(),
      manifest: `${backup}.json`,
    };
    if (!apply) {
      return { ...plan, applied: false };
    }
    this.requireAllQuiescent();
    this.validate();
    const current = owned(this.root, true, 0o700);
    requireThat(
      current.dev === info.dev && current.ino === info.ino,
      "Candidate root changed; uninstall refused."
    );
    writeFile(plan.manifest, jsonBytes(plan));
    syncDirectory(dirname(this.root));
    this.hooks.checkpoint?.("uninstall-manifest");
    if (!publishDirectoryExclusive(this.root, backup)) {
      unlinkSync(plan.manifest);
      syncDirectory(dirname(this.root));
      throw new Error("Uninstall destination exists; channel preserved.");
    }
    syncDirectory(dirname(this.root));
    return { ...plan, applied: true };
  }
  async install(
    version: string,
    archive?: string,
    checksum?: string,
    upgrade = false
  ) {
    candidateVersion(version);
    requireThat(
      Boolean(archive) === Boolean(checksum),
      "--archive and --sha256 must be supplied together."
    );
    if (checksum) {
      requireThat(
        SHA256.test(checksum),
        "Expected archive SHA-256 is required."
      );
    }
    const current = this.presentSelection();
    if (Object.hasOwn(this.state.installed, version)) {
      if (archive) {
        canonical(archive);
        owned(archive);
        requireThat(
          digest(archive) === checksum &&
            checksum ===
              privateJson(this.path(`versions/${version}/.receipt.json`))
                .archive_sha256,
          "Installed version differs from supplied archive."
        );
      }
      if (upgrade && version !== current) {
        this.requireRetainedManager();
        requireThat(
          current === null || compareCandidateVersions(version, current) > 0,
          "Upgrade must increase the prerelease version. To use an installed older version, run: hack-next --manager select --version VERSION"
        );
        requireThat(
          composeOnly(this.platform) ||
            current === null ||
            this.homeOwner(version) === this.homeOwner(current),
          `That installed version belongs to a different native home; keep the current data selection or choose it explicitly with: hack-next --manager select --version ${version}`
        );
        this.selectForNewLaunches(version);
      }
      return;
    }
    requireThat(
      !upgrade ||
        current === null ||
        compareCandidateVersions(version, current) > 0,
      "Upgrade must increase the prerelease version. To use an installed older version, run: hack-next --manager select --version VERSION"
    );
    this.requireRetainedManager();
    // Keep the writer/lifetime leases, but let new launches proceed throughout
    // download, extraction and verification. Only publication needs a snapshot
    // lock; a launch releases it immediately after spawning its pinned child.
    const coordinated = this.releaseSelectionLock !== null;
    // The publication mutex excludes another installer. A killed download's
    // private stage is disposable; published versions and user homes are not.
    for (const name of readdirSync(this.root)) {
      if (!STAGE.test(name)) {
        continue;
      }
      const abandoned = this.path(name);
      owned(abandoned, true, 0o700);
      rmSync(abandoned, { recursive: true });
      syncDirectory(this.root);
    }
    const stage = this.path(`.stage-${nonce()}`);
    mkdirSync(stage, { mode: 0o700 });
    const created = lstatSync(stage);
    try {
      this.releaseSelectionLock?.();
      const input = archive
        ? { archive: canonical(archive), checksum: checksum as string }
        : await officialArchive(stage, version, undefined, this.platform);
      const installation = join(stage, "installation");
      mkdirSync(installation, { mode: 0o700 });
      const verified = extractArchive({
        ...input,
        destination: join(installation, "bundle"),
        version,
        platform: this.platform,
        signatures: (bundle) => this.signatures(bundle),
      });
      // An upgrade inherits the selected lineage, including a legacy installation
      // that already owns data. Independent old installations stay independent.
      const homeOwner =
        current === null ? this.missingSelectedOwner : this.homeOwner(current);
      const shared =
        !composeOnly(this.platform) &&
        homeOwner !== undefined &&
        compareCandidateVersions(homeOwner, version) < 0;
      const homeDirectory = shared
        ? this.path(`versions/${homeOwner}`)
        : installation;
      const homes: Record<string, ReturnType<Channel["homeIdentity"]>> = {};
      for (const name of versionHomes(this.platform)) {
        const home = join(homeDirectory, name);
        if (!shared) {
          mkdirSync(home, { mode: 0o700 });
          syncDirectory(home);
        }
        homes[name] = this.homeIdentity(home);
      }
      writeFile(
        join(installation, ".receipt.json"),
        jsonBytes({
          ...(shared
            ? { schema: "hack.prerelease-version/v2", home_owner: homeOwner }
            : { schema: "hack.prerelease-version/v1" }),
          metadata: verified.identity,
          archive_sha256: input.checksum,
          checksums: verified.manifest,
          homes,
        })
      );
      syncDirectory(installation);
      if (coordinated) {
        this.acquireSelectionSnapshot();
      }
      this.validate();
      const destination = this.path(`versions/${version}`);
      // A crash after directory publication can leave a complete version
      // outside the selection receipt. Never replace it, and never trust
      // its self-reported hash alone. The stage above is independent proof.
      const retained = lexists(destination);
      requireThat(
        !Object.hasOwn(this.state.installed, version),
        "Refusing to overwrite a retained candidate version."
      );
      const sha256 = retained
        ? this.verifyInterruptedInstall(
            version,
            installation,
            shared ? homeOwner : version
          )
        : digest(join(installation, ".receipt.json"));
      // Bootstrap selects its first version. Later installs only retain bytes;
      // forward upgrades atomically select them for subsequent launches.
      const selecting =
        upgrade ||
        (current === null && Object.keys(this.state.installed).length === 0);
      const state = {
        ...this.state,
        schema: shared ? "hack.prerelease-selection/v2" : this.state.schema,
        installed: {
          ...this.state.installed,
          [version]: shared ? { sha256, home_owner: homeOwner } : sha256,
        },
        selected: selecting ? version : this.state.selected,
        previous:
          selecting && version !== this.state.selected
            ? current
            : this.state.previous,
      };
      // A missing version still has its old receipt hash on disk. Pin the
      // verified replacement before its directory appears, so interruption
      // cannot leave a present directory bound to the obsolete hash.
      if (this.missing.has(version)) {
        atomicJson(
          this.path(".selection.json"),
          { ...this.state, schema: state.schema, installed: state.installed },
          this.hooks.checkpoint
        );
      }
      publishAndSync(
        destination,
        () => {
          if (!retained) {
            renameSync(installation, destination);
          }
        },
        () => {
          // Also finish a previous publication whose parent sync failed.
          this.hooks.checkpoint?.("sync:version");
          syncDirectory(dirname(destination));
        }
      );
      this.hooks.checkpoint?.("version-published");
      if (!this.missing.has(version) || selecting) {
        atomicJson(this.path(".selection.json"), state, this.hooks.checkpoint);
      }
      this.state = state;
      this.missing.clear();
      this.missingSelectedOwner = undefined;
    } finally {
      // Root entry enumeration and deletion must share snapshot coordination,
      // including verification failure before the normal publication reacquire.
      if (coordinated) {
        this.acquireSelectionSnapshot();
      }
      // Only this invocation's stage, with the identity recorded at creation, is ours.
      try {
        const info = lstatSync(stage);
        if (
          info.isDirectory() &&
          info.uid === process.getuid?.() &&
          info.dev === created.dev &&
          info.ino === created.ino
        ) {
          rmSync(stage, { recursive: true });
          syncDirectory(this.root);
        }
      } catch {
        /* Cleanup cannot replace the original failure or undo publication. */
      }
    }
  }
  /** Called under the publication and selection locks, after validation. */
  private verifyInterruptedInstall(
    version: string,
    installation: string,
    expectedOwner: string
  ): string {
    const path = this.path(`versions/${version}/.receipt.json`);
    const sha256 = digest(path);
    const { directory } = this.verifyVersion(version, sha256, expectedOwner);
    const actual = privateJson(path);
    const expected = privateJson(join(installation, ".receipt.json"));
    if (expectedOwner === version) {
      // A fresh, independent home could never have served a launch before
      // registration. Its recorded inodes were checked by verifyVersion.
      for (const name of versionHomes(this.platform)) {
        requireThat(
          readdirSync(join(directory, name)).length === 0,
          "Refusing to select a populated unregistered candidate home."
        );
      }
      expected.homes = actual.homes;
    }
    requireThat(
      sameJson(actual, expected) &&
        digest(join(directory, "bundle/SHA256SUMS")) ===
          digest(join(installation, "bundle/SHA256SUMS")),
      "The retained candidate does not match the verified archive. No files were replaced."
    );
    this.signatures(join(directory, "bundle"));
    return sha256;
  }
  /** Forward selection only: immutable bundles and shared homes stay in place.
   * Native compatibility/admission remains the executor's responsibility; this
   * does not stop a pool, migrate its state, or restart a daemon.
   */
  private selectForNewLaunches(version: string) {
    const state = {
      ...this.state,
      previous: this.presentSelection(),
      selected: version,
    };
    atomicJson(this.path(".selection.json"), state, this.hooks.checkpoint);
    this.state = state;
  }
  private requireRetainedManager() {
    requireThat(
      digest(this.path("manager")) === digest(this.source),
      "Retained manager differs from this installer; use the retained manager (hack-next --manager), or replace it first: run this installer with --root <channel root> upgrade-manager. A separate --root also works."
    );
  }
  private readManagerUpgrade() {
    const plan = privateJson(this.path(JOURNAL));
    exact(plan, [
      "schema",
      "stage",
      "from_sha256",
      "to_sha256",
      "channel_sha256",
      "selection_sha256",
    ]);
    requireThat(
      plan.schema === "hack.prerelease-manager-upgrade/v2" &&
        typeof plan.stage === "string" &&
        STAGE.test(plan.stage),
      "Malformed manager upgrade journal."
    );
    for (const key of [
      "from_sha256",
      "to_sha256",
      "channel_sha256",
      "selection_sha256",
    ]) {
      requireThat(
        typeof plan[key] === "string" && SHA256.test(plan[key]),
        "Malformed manager upgrade digest."
      );
    }
    requireThat(
      (this.hooks.predecessors ?? REVIEWED_PREDECESSORS).includes(
        String(plan.from_sha256)
      ) && plan.to_sha256 === digest(this.source),
      "Manager recovery requires the same reviewed installer and a known predecessor."
    );
    const stage = this.path(plan.stage);
    owned(stage, true, 0o700);
    requireThat(
      sameJson(
        readdirSync(stage).sort(),
        [
          "manager-before",
          "manager-after",
          "channel-before.json",
          "channel-after.json",
        ].sort()
      ),
      "Foreign manager upgrade staging entry."
    );
    for (const name of readdirSync(stage)) {
      owned(join(stage, name), false, 0o600);
    }
    const before = privateJson(join(stage, "channel-before.json"));
    const after = privateJson(join(stage, "channel-after.json"));
    requireThat(
      digest(join(stage, "manager-before")) === plan.from_sha256 &&
        digest(join(stage, "manager-after")) === plan.to_sha256 &&
        digest(join(stage, "channel-before.json")) === plan.channel_sha256 &&
        before.manager_sha256 === plan.from_sha256 &&
        sameJson(after, { ...before, manager_sha256: plan.to_sha256 }),
      "Manager upgrade staging changed."
    );
    owned(this.path("manager"), false, 0o500);
    privateJson(this.path(".channel.json"));
    privateJson(this.path(".selection.json"));
    const currentHash = digest(this.path("manager"));
    const current = readFileSync(this.path(".channel.json"));
    const oldReceipt = readFileSync(join(stage, "channel-before.json"));
    const newReceipt = readFileSync(join(stage, "channel-after.json"));
    requireThat(
      (currentHash === plan.from_sha256 && current.equals(oldReceipt)) ||
        (currentHash === plan.to_sha256 &&
          (current.equals(oldReceipt) || current.equals(newReceipt))),
      "Manager upgrade publication state changed."
    );
    requireThat(
      digest(this.path(".selection.json")) === plan.selection_sha256,
      "Selection changed during manager upgrade; inspection required."
    );
    owned(this.path("bin"), true, 0o700);
    owned(this.path("bin/hack-next"), false, 0o755);
    requireThat(
      readFileSync(this.path("bin/hack-next")).equals(launcherBytes()),
      "Custom launcher cannot be upgraded."
    );
    return plan;
  }
  upgradeManager() {
    this.validate(true);
    const pending = lexists(this.path(JOURNAL));
    owned(this.source);
    const target = readFileSync(this.source);
    const targetHash = hash(target);
    const currentHash = digest(this.path("manager"));
    if (!pending) {
      if (currentHash === targetHash) {
        return;
      }
      requireThat(
        (this.hooks.predecessors ?? REVIEWED_PREDECESSORS).includes(
          currentHash
        ),
        "Unknown or customized manager; explicit upgrade supports only reviewed predecessors."
      );
      requireThat(
        readFileSync(this.path("bin/hack-next")).equals(launcherBytes()),
        "Custom launcher cannot be upgraded."
      );
    }
    // The reviewed image is replaced by atomic rename; running managers retain
    // their old image and lifetime lease. No bundle or runtime home is changed.
    this.validate(true);
    if (!pending) {
      const stage = this.path(`.stage-${nonce()}`);
      mkdirSync(stage, { mode: 0o700 });
      const before = readFileSync(this.path(".channel.json"));
      const after = {
        ...privateJson(this.path(".channel.json")),
        manager_sha256: targetHash,
      };
      writeFile(
        join(stage, "manager-before"),
        readFileSync(this.path("manager"))
      );
      writeFile(join(stage, "manager-after"), target);
      writeFile(join(stage, "channel-before.json"), before);
      writeFile(join(stage, "channel-after.json"), jsonBytes(after));
      const plan = {
        schema: "hack.prerelease-manager-upgrade/v2",
        stage: stage.split("/").at(-1),
        from_sha256: currentHash,
        to_sha256: targetHash,
        channel_sha256: hash(before),
        selection_sha256: digest(this.path(".selection.json")),
      };
      writeFile(join(stage, "journal.json"), jsonBytes(plan));
      syncDirectory(stage);
      this.validate();
      publishAndSync(
        this.path(JOURNAL),
        () => renameSync(join(stage, "journal.json"), this.path(JOURNAL)),
        () => {
          this.hooks.checkpoint?.("sync:journal");
          syncDirectory(stage);
          syncDirectory(this.root);
        }
      );
      this.hooks.checkpoint?.("upgrade-journal");
    }
    this.validate(true);
    const plan = this.readManagerUpgrade();
    const stage = this.path(String(plan.stage));
    if (digest(this.path("manager")) !== targetHash) {
      atomicFile(
        this.path("manager"),
        readFileSync(join(stage, "manager-after")),
        0o500,
        this.hooks.checkpoint
      );
    }
    this.hooks.checkpoint?.("upgrade-manager");
    this.validate(true);
    if (
      !readFileSync(this.path(".channel.json")).equals(
        readFileSync(join(stage, "channel-after.json"))
      )
    ) {
      atomicFile(
        this.path(".channel.json"),
        readFileSync(join(stage, "channel-after.json")),
        0o600,
        this.hooks.checkpoint
      );
    }
    this.hooks.checkpoint?.("upgrade-receipt");
    this.validate(true);
    publishAndSync(
      this.path(JOURNAL),
      () => unlinkSync(this.path(JOURNAL)),
      () => {
        this.hooks.checkpoint?.("sync:journal-removed");
        syncDirectory(this.root);
      }
    );
    this.validate();
  }
  /**
   * Runs the selected CLI. `childUmask` is the caller's umask: the manager
   * keeps a private umask (077) for its own files, and the CLI must not
   * inherit it. Under 077 every file the CLI writes is owner-only, and on
   * Linux the non-root containers that read its bind-mounted configs exit
   * with "permission denied" (HACK-2381).
   */
  async run(arguments_: string[], childUmask?: number) {
    const compose = composeOnly(this.platform);
    const nativeCommand =
      arguments_.filter((argument) => argument !== "--no-interactive")[0] ===
      "native";
    let backend =
      process.env.HACK_RUNTIME_BACKEND || (compose ? "compose" : "native");
    requireThat(
      backend === "native" || backend === "compose",
      `HACK_RUNTIME_BACKEND must be native or compose (unset selects ${compose ? "compose" : "native"}).`
    );
    if (compose) {
      // `native ...` commands still reach the CLI on Compose, which answers
      // them itself (`native setup` refuses with E_UNSUPPORTED_PLATFORM).
      requireThat(backend === "compose", COMPOSE_ONLY_NATIVE_REFUSAL);
    } else if (nativeCommand) {
      // Explicit native operations select native setup even from a Compose shell.
      backend = "native";
    }
    const version = this.state.selected;
    requireThat(
      version !== null,
      "No candidate selected. Use your ordinary stable hack command."
    );
    const entry = this.state.installed[version];
    requireThat(entry, "Missing selected receipt.");
    const checksum = receiptHash(entry);
    // Reuse only the receipt verified under this launch's lock. Any other
    // launch must hash the version before inspecting the launcher.
    const verified = this.lockVerified?.get(version);
    this.lockVerified?.delete(version);
    const directory =
      verified?.checksum === checksum
        ? verified.directory
        : this.verifyVersion(version, checksum, this.homeOwner(version))
            .directory;
    this.signatures(join(directory, "bundle"));
    const features = launcherFeatures(directory);
    if (backend === "native" && !nativeCommand && features.selection) {
      backend = "select";
    }
    if (backend === "native") {
      const override = process.env.HACK_NATIVE_HOME?.trim();
      requireThat(
        !override || override === this.nativeHome(version),
        // Name the selected bundle's script by path because it is outside PATH.
        `hack-next uses its receipt-owned native home for safe upgrades; for a custom HACK_NATIVE_HOME run the bundle's launcher directly: ${quoteShellWord(this.path(`versions/${version}/bundle/hack-v5`))}`
      );
    }
    const lease = features.lease ? this.launchLease : undefined;
    const env = this.environment(version, backend);
    // A marked bundle can go directly to the verified CLI even for explicit
    // native commands. Preserve hack-v5's autostart policy and pass the
    // receipt-owned homes, never an inherited native override.
    const useScript = backend === "native" && lease === undefined;
    if (backend === "native" && !useScript) {
      env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
    }
    return await this.launch({
      executable: join(
        directory,
        useScript ? "bundle/hack-v5" : "bundle/hack-cli"
      ),
      arguments_,
      childUmask,
      env,
      lease,
    });
  }

  // Old bundles still use a supervised child.
  // Restore the private umask if exec fails or the manager keeps running.
  private async launch({
    executable,
    arguments_,
    childUmask,
    env,
    lease,
  }: {
    readonly executable: string;
    readonly arguments_: string[];
    readonly childUmask: number | undefined;
    readonly env: NodeJS.ProcessEnv;
    readonly lease: number | undefined;
  }) {
    Reflect.deleteProperty(env, "HACK_CANDIDATE_LEASE_FD");
    const spawnChild = () =>
      Bun.spawn([executable, ...arguments_], {
        env,
        stdin: "inherit",
        stdout: "inherit",
        stderr: "inherit",
      });
    const managerUmask =
      childUmask === undefined ? null : process.umask(childUmask);
    let child: ReturnType<typeof spawnChild>;
    try {
      if (lease !== undefined) {
        execCandidate({ executable, args: arguments_, env, lease });
      }
      child = spawnChild();
      this.releaseSelectionLock?.();
    } finally {
      if (managerUmask !== null) {
        process.umask(managerUmask);
      }
    }
    const handlers = new Map<NodeJS.Signals, () => void>();
    try {
      for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
        const forward = () => child.kill(signal);
        handlers.set(signal, forward);
        process.on(signal, forward);
      }
      const code = await child.exited;
      if (child.signalCode) {
        return subprocessSignalExitStatus(child.signalCode, 0);
      }
      return code;
    } finally {
      for (const [signal, handler] of handlers) {
        process.off(signal, handler);
      }
    }
  }
}

import { parseJson as parseJsonStatus } from "./integrity.ts";

/** Restore only the exact retained channel; an occupied original root is never replaced. */
export function rollbackUninstall(
  root: string,
  manifestPath: string,
  source: string,
  platform: BundlePlatform = DEFAULT_BUNDLE_PLATFORM
) {
  canonical(root);
  canonical(manifestPath);
  canonical(source);
  const plan = privateJson(manifestPath);
  const stable = plan.schema === "hack.prerelease-uninstall/v2";
  exact(plan, [
    "schema",
    "from",
    "to",
    stable ? "volume_uuid" : "device",
    "inode",
    "manager_sha256",
    "versions",
    "manifest",
  ]);
  requireThat(
    (stable || plan.schema === "hack.prerelease-uninstall/v1") &&
      plan.from === root &&
      plan.manifest === manifestPath &&
      typeof plan.to === "string",
    "Invalid uninstall manifest."
  );
  const backup = canonical(plan.to as string);
  requireThat(
    dirname(backup) === dirname(root) &&
      basename(backup).startsWith(`.${basename(root)}.uninstalled-`) &&
      /^[a-f0-9]{32}$/.test(basename(backup).slice(-32)) &&
      manifestPath === `${backup}.json`,
    "Uninstall manifest target is not its retained sibling."
  );
  const retained = new Channel(backup, source, {}, platform);
  const release = retained.lock(false, false, root);
  try {
    const info = owned(backup, true, 0o700);
    const marker = privateJson(join(backup, ".channel.json"));
    requireThat(
      (stable
        ? marker.schema === VOLUME_SCHEMA &&
          plan.volume_uuid === marker.volume_uuid &&
          marker.volume_uuid === darwinVolumeUuid(backup, info)
        : marker.schema === DEVICE_SCHEMA &&
          info.dev === plan.device &&
          marker.device === info.dev) &&
        info.ino === plan.inode &&
        marker.root === root &&
        marker.inode === info.ino &&
        marker.uid === process.getuid?.() &&
        digest(join(backup, "manager")) === plan.manager_sha256 &&
        digest(source) === plan.manager_sha256,
      "Retained channel identity changed; rollback refused."
    );
    requireThat(
      publishDirectoryExclusive(backup, root),
      "Original channel path is occupied; nothing replaced."
    );
    syncDirectory(dirname(root));
    new Channel(root, join(root, "manager"), {}, platform).validate();
    return { restored: root, manifest: manifestPath };
  } finally {
    release();
  }
}

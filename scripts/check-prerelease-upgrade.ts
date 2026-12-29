#!/usr/bin/env bun
/**
 * Release gate (HACK-2262): before a prerelease publishes, install the previous
 * published prerelease into a fresh channel with that release's own standalone
 * manager, then upgrade it to the candidate with the documented command, which
 * runs the channel's retained (previous) manager:
 *
 *   <root>/bin/hack-next --manager upgrade --version <candidate> --archive ... --sha256 ...
 *
 * The gate fails when that upgrade fails. It then also reports whether the
 * documented extra step works (the candidate's standalone manager running
 * `upgrade-manager` on the channel, then the same upgrade). A release may pass on
 * that step only for the known next.38 refusal of hack-cli-compat, with
 * HACK_PRERELEASE_ACCEPT_MANAGER_STEP=1. The release owner opts in at dispatch.
 * The release notes explain which manager to verify and run first.
 *
 * It executes the previous release only when its manager is a reviewed
 * predecessor and its archive is pinned in this file; release assets are
 * mutable. The managers run with a fixed environment (no token, no output path),
 * the candidate is installed from copies, and the gate fails if the packaged
 * candidate assets changed while it ran.
 *
 * Inputs: HACK_PRERELEASE_VERSION, HACK_PRERELEASE_OUTPUT (the packaged candidate
 * assets) and a GitHub token for `gh` (GH_TOKEN). It starts no runtime and
 * changes nothing outside its own temp directory.
 *
 * It gates the host's platform. On Apple Silicon macOS that is the native
 * bundle. On Linux x86_64 or arm64 it is the Compose bundle, with that
 * platform's manager and archive (HACK_PRERELEASE_OUTPUT is then the Linux
 * build job's package directory). Which Linux leg runs is decided from reviewed
 * history, `PUBLISHED_LINUX_RELEASES`, never from what a release's asset list
 * happens to hold (see `linuxGateDecision`). While that history is empty and
 * the previous release has no Linux assets, there is no Linux install to
 * upgrade: the gate says so and instead installs the candidate into a fresh
 * channel, deselects, selects, rolls back and uninstalls it. Once a Linux
 * release is in reviewed history, the previous release must be pinned and its
 * assets present, and the gate upgrades that install with its retained
 * manager, as on macOS.
 */
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  realpathSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { REVIEWED_PREDECESSORS } from "./installer/channel.ts";
import { LINUX_SUMS } from "./installer/download.ts";
import {
  type BundlePlatform,
  bundleArchiveName,
  candidateVersion,
  compareCandidateVersions,
  composeOnly,
  digest,
  hostBundlePlatform,
  type LINUX_BUNDLE_PLATFORMS,
  managerAssetName,
  newerReleaseMemberMessage,
  UNSUPPORTED_HOST,
} from "./installer/integrity.ts";

const REPOSITORY = "hack-dance/hack";
const PLATFORM = "darwin-arm64";
export const MANAGER_ASSET = "hack-next-manager-darwin-arm64";
const TAG = /^v(5\.\d+\.\d+-next\.\d+)$(?![\s\S])/;

/**
 * Published prereleases, pinned in review: each release's manager
 * (`INSTALLER-SHA256SUMS`) and archive (`SHA256SUMS`) digests when it published.
 * Release assets can be replaced after publication, so the gate executes a
 * previous release only when both match this release's own pins; the manager
 * must also be a reviewed predecessor. Binding the manager to its release stops
 * a later reviewed manager from standing in for an older one and hiding exactly
 * the incompatibility this gate exists to catch. Add each release when it
 * publishes.
 */
export const PUBLISHED_RELEASES: Readonly<
  Record<string, { readonly manager: string; readonly archive: string }>
> = {
  "5.0.0-next.17": {
    manager: "85bbe4f064b3277efc88a9f79c197e81950ab8881320aef1b3443b70d95b530f",
    archive: "6f63804f5f81935ba9cfa05ab085e1ccbffc789e89633277547b0e85da1e1466",
  },
  "5.0.0-next.18": {
    manager: "90d1bc60bfd2b7eaad48dcf56ad45264f395c0ac1a8c4530e986be7fa194d4d9",
    archive: "da7c3e74629c049a25c40fbe95c5aa35433f241499065df372a23b27ee95aaee",
  },
  "5.0.0-next.19": {
    manager: "ba47091559a80b2abbb246b8e86c5530b8ddb068973f5136e120d36e2003fae6",
    archive: "57efde68a6424fc7cf0c710d058735b1e3a50cbac8e2f211b0208572aed33086",
  },
  "5.0.0-next.20": {
    manager: "2e9183b4ce7b4c4c5659f9ae33677699e1cdc9f5553e1b668bbbe6ea6846ac7b",
    archive: "a20c32bb090f7535e167702f37910812130b45d96d2d5eb930588328a1f31060",
  },
  "5.0.0-next.21": {
    manager: "af7d25e2db3e5d0edf8d0e308a49db928f1bc7f138beb54b9d3b0ccae83ee423",
    archive: "7e7f887a09d435ee20a4dfd0afe7b33eb5a171660937efd443fac73ecc09ff0e",
  },
  "5.0.0-next.22": {
    manager: "df75f28ef2fdd892e9d17f5528171117488b426a2fe9140ac3dd9add924ae45a",
    archive: "a0d36c68d0e670a2d9b8dfad895136a17fa6706fc7b84072a962afa6d1994f51",
  },
  "5.0.0-next.23": {
    manager: "c9cc02744bf801986f8962699fe633566790cb3a6e7bfff2beb0536107a56b66",
    archive: "c17cb20bfe955fb188273701f8e39016cd7e4394ebc6cb7a1714959ff2a842a4",
  },
  "5.0.0-next.24": {
    manager: "892c4cdf3a99e309df4b4d406f7e76e2b422b72f4dd2a47bef1f0b36dd29ee27",
    archive: "b77eb0908d62db66fda707ec66e2c237ae217ea340b128ebafcb57d0ee60e59d",
  },
  "5.0.0-next.25": {
    manager: "dfba3ea7bfcfbeffd5de38e0d3b0818657912764cd184d949e04deec00edb153",
    archive: "01f5a7a469a6087c78a1491a9ac82feffb48018a534fa227a8a636e1b8c3aed1",
  },
  "5.0.0-next.26": {
    manager: "8467fe1b4ff48074ab1fd8d1ad96dcbc9f72639de9432dae59b1817fa9f97748",
    archive: "3146de32ea692882f9be489ce4f6fc2bc264ea7cdc9905ad1388305281e84718",
  },
  "5.0.0-next.27": {
    manager: "a6d93f87e701383de9341fa08aa9df1cce029f8dd44d03cac0e5b68ee6d93152",
    archive: "2f1ddbbc85b9e356568709fd95de968f3d909254055eb1897cfc40187ba793aa",
  },
  "5.0.0-next.28": {
    manager: "90bf732b23d413df314352632b8808cc191e3681543746ce2e81ccbf0ad4d894",
    archive: "d85593a034f19043fd3c91894f7b28a91a9116fe2e63c0d3968aa359fc173af9",
  },
  "5.0.0-next.29": {
    manager: "cb5fe2ca7ce491bdd3ade6708ad39dfeea395cd182fb232d9e9d1955b24463e0",
    archive: "ea85a932a229a3a9d5e735c9edbb6ed22c506b6bee0d81ac01178f704e26f766",
  },
  "5.0.0-next.30": {
    manager: "cc4d000ef2e4402a2bff0f69161fcd420fe073a5f0a576d9b4f8536af274d548",
    archive: "f45b9f3d78d18a39811f31f3cc8b66f755ef396eacd6b93572aaed0502f1fb34",
  },
  "5.0.0-next.32": {
    manager: "70545c92287db32a9125f7394d9b74ea2a11c88db9c71c40761887b76f08dd80",
    archive: "530270463a4e74fe35a26861339e795b6a4f7cc8871aa146c21494d2b272f474",
  },
  "5.0.0-next.34": {
    manager: "7594992d32a757631497b4b6f03e1129a19ede573d67840d6761ccf8298f9c58",
    archive: "e33a435de35800b07806933853499c69c2027e5b81031df0c20d80f70b5c196b",
  },
  "5.0.0-next.35": {
    manager: "231153d3e6d27db12d42a1019abdeedff0a981072a571f3b5966e79d51b5f872",
    archive: "77fa94d7f3d3b5bf865bebe78c7cf0880834f9aa58e738cc33b3de398c3cd5f2",
  },
  "5.0.0-next.36": {
    manager: "8ee9fef8f8df749fae668c2fb23fa04a4d067b29e3cc43777c537bf3ed518439",
    archive: "a3955d9868b41dc4d7ddc8a21eebd84634a812c88416d47fc0b4ee5c2ea6aa39",
  },
  "5.0.0-next.37": {
    manager: "82854183ef4fa41ad4c56c563c16bb111a8c20bf9d0cd8fe7237801ec36fe74b",
    archive: "c4aa227e9f0b84b5d62066792e8cd715657752800e48f82f0a43afba94a4dff5",
  },
  "5.0.0-next.38": {
    manager: "8b1d0398d5c93152e5920e278b11f367149ef9c0a88eeb6c21f89932a74b8dfb",
    archive: "7d4b0d3ca1761cf347c4e5088a39da77f662013ba3e0802ea9f416d77f050b7f",
  },
  "5.0.0-next.39": {
    manager: "2231b071ce6804583ae6e02f6c49ac9b4272d8172610fc529f76eb8d9421686d",
    archive: "6b14994a8fd53ad9ed8b92a5873155ca33b31f8d50718375c0cffae3409f6e17",
  },
  "5.0.0-next.40": {
    manager: "5139ff20bc65a72312dc8794ec37d9c33f8757a19104ac2d3733bffb7103c572",
    archive: "fd902e4c246054aef2b3503d258ce99c7d3f6896cd7f656a9dc81defc86cb2fc",
  },
  "5.0.0-next.41": {
    manager: "79658646aeaf5d2dd5a9bb2631c12d9a2c858441ad2992362f4d0d9a242d56da",
    archive: "e924cd146bc6c049afe26c232f468eb2b8ee588549e61c8fd378da9ac26183f4",
  },
};

/**
 * The same pins for the Linux assets (`SHA256SUMS-linux`), per release and
 * platform. Kept beside `PUBLISHED_RELEASES`, whose entries stay the macOS
 * pair. 5.0.0-next.23 is the first release with Linux assets. Add both
 * platforms for each release, and each manager to `REVIEWED_PREDECESSORS`.
 */
export const PUBLISHED_LINUX_RELEASES: Readonly<
  Record<
    string,
    Readonly<
      Partial<
        Record<
          (typeof LINUX_BUNDLE_PLATFORMS)[number],
          { readonly manager: string; readonly archive: string }
        >
      >
    >
  >
> = {
  "5.0.0-next.23": {
    "linux-x86_64": {
      manager:
        "e946ba95a49018b0eff8ff81161d1ccf1a086627773e62a30db53e4e94c9195b",
      archive:
        "21a3709c8b78adaa1f399b3c91d3213862fc51cfaefbf0a0e6d06ff76fd7bb6f",
    },
    "linux-arm64": {
      manager:
        "be1599a85cd4251df4a9779f2e7fa16480094ebb48ec97ca4e9dad6dd73d0094",
      archive:
        "6874a73a1cea9410527b4831ffec7a46c4bccb28312620adfd335e0fb01d40de",
    },
  },
  "5.0.0-next.24": {
    "linux-x86_64": {
      manager:
        "00e6e01b05bd6f05ac32a41ab06b7309767d701653b220ede5148c2ffb66388c",
      archive:
        "379a0aa616fbc956e5871bc010f201eb9fead450dab462de124efdf23e7845ab",
    },
    "linux-arm64": {
      manager:
        "f52beab69e5ec62e237da74ae64a0cdef7887bcae51380ca6a0270e4b45e4d27",
      archive:
        "1636630b2a378c8d3aeb97f8015cd3c8d61c3db4d8a6e49637085d020ad7fbf6",
    },
  },
  "5.0.0-next.25": {
    "linux-x86_64": {
      manager:
        "6219e16a7b2d3eb83eaa440315829c4d77fb20af0f74664d04d8491899ea6404",
      archive:
        "30a79d0df88a947df76f229eee658dd40c7b2ab0faf42345c5ee3a71ba683912",
    },
    "linux-arm64": {
      manager:
        "a07bd7d5cd8cf6c0788c1ab2d9cd29d481850e73065709683d3c2c372182fbc4",
      archive:
        "9cd6943ccab29d18c7facd29051a1910b6a8e7e12f1ce5ed921a55e1e352bf44",
    },
  },
  "5.0.0-next.26": {
    "linux-x86_64": {
      manager:
        "03a03c78db05cfe0e60504e6cdbc27816398fdd310a984fa09058f037c966179",
      archive:
        "264a1143728f2616844a5b1c7502d54f76accfb12f1f7f401ce240ae1fffac66",
    },
    "linux-arm64": {
      manager:
        "3a4c3eca6e3c6df615342a3e4b39ac2dae2dd74d6b74e001595d87f7d244e4d9",
      archive:
        "b25ed73e6ef0e6a045b2d426bab31e613a2e78742298bbf88e3388809f6048f7",
    },
  },
  "5.0.0-next.27": {
    "linux-x86_64": {
      manager:
        "22d201e99bb4d31aead14b0685c8853f38fce6167a2f5ea8940da5d44fbbe946",
      archive:
        "acf6dc97a8cdbcaabfa031208d4888e81d6010547c9807294bcb2639176c687b",
    },
    "linux-arm64": {
      manager:
        "61ec352c6dd8c09830f29bbf53e8acec262e0e0d001d2664fa64ca14cfdcc849",
      archive:
        "346826a5884d4365bea730dd6d004bb378e60f38d13bef3709f581c6aa8151c0",
    },
  },
  "5.0.0-next.28": {
    "linux-x86_64": {
      manager:
        "44769f55357ca18dad0374a83fc506f9f72723c42ce5424d2fe30d39ba766901",
      archive:
        "143cc4a7194c6f308114b569ca45e6c57ad7bf88c9c0dcfdd4e91a4c00206d6c",
    },
    "linux-arm64": {
      manager:
        "6f9c44bd3fb8c251aa8dad45105ac97609c37a6ac8ad9e1dadea58713c42c8bc",
      archive:
        "7c85dc734b4a3178ec3cb33d13908c71925160f4fa3074451289eed5c77d58f0",
    },
  },
  "5.0.0-next.29": {
    "linux-x86_64": {
      manager:
        "9f1579c35c2f20a6a0e741ebac39e326e0c22f4f38167fa950351b7473c72220",
      archive:
        "14a753aae962c12678580f93dce86aa53077f6c18bf4267a8b8c68d64ed1e24e",
    },
    "linux-arm64": {
      manager:
        "772d719cdcb048f5eb67a6a36151970962cbc2595a357f064a57991fb12099ab",
      archive:
        "848752215a51317462d7432f5b8bc7184d14eb29238a22faae4507d2b215a5d1",
    },
  },
  "5.0.0-next.30": {
    "linux-x86_64": {
      manager:
        "06c15d82541b983be868e89e942408c4a0ebb3110d21c4e53bbdea1d902802d0",
      archive:
        "1948145f86381baa2943fa94eca1e65587b29ed98600f1c062b821eaf690fd32",
    },
    "linux-arm64": {
      manager:
        "9a1c16e597fcd80730cee364b6ce07da26ed0a90607583fa9ccdfb5eb2bf4192",
      archive:
        "ecc5df500796579f3b9c3f4cadd9ec70dced2142e4fb979029fb74f3a4bdcf1c",
    },
  },
  "5.0.0-next.32": {
    "linux-x86_64": {
      manager:
        "9c48a1921d04dfcaa2f34e89574f94bbacf43dfc10a9630fa3dff2f7e61e36c4",
      archive:
        "d0d78c5248b4daf9a8893c3e703a1b7bf1dabfdce9cb3c5aac907c6f1002ad4f",
    },
    "linux-arm64": {
      manager:
        "67c27c4474bb4ae33d150decb4034775193edafa69e6b56249607f9c14ab86db",
      archive:
        "fcc5cec068f000870ae3e79cc4560e4120537b592c96890c6f9cc8418c1b113d",
    },
  },
  "5.0.0-next.34": {
    "linux-x86_64": {
      manager:
        "f2ac8989e4ffca8974cf17ee752240057f79e6a085d7ea1a4bfef4595b5686a3",
      archive:
        "2c52fdbf80ba221e958e31e5e4931de3a0a9fc5bef71c29f249ed7de5e211ac4",
    },
    "linux-arm64": {
      manager:
        "a04ce7cc98266dbac2b4b0599b17a84868d530bd8b89f4a1f97b53c678e50986",
      archive:
        "831ff286a819ad1ac0368f6ffff88dc2a9c69bd93d9a60cebf632df4d09a40ed",
    },
  },
  "5.0.0-next.35": {
    "linux-x86_64": {
      manager:
        "95adb0550a8da554c13b8a676e8ea15718a7bedca7be0f522ce0ab8344770a73",
      archive:
        "cb449de02324ba59fc0986763e35805b56bc766ac4f03ef15b44b61c9a2515e9",
    },
    "linux-arm64": {
      manager:
        "a11036a7742335069e24c0ec0189dc559782902d21ac22d467136efd427a0432",
      archive:
        "8b5976784f95c360ddb69d140eda872b03d7cee499723196aa7c76ce9a4322db",
    },
  },
  "5.0.0-next.36": {
    "linux-x86_64": {
      manager:
        "00b2b47405beee1d4572c98cdb2b99540c76f1c5bae15ca22585fc6ca5bd6092",
      archive:
        "bfe694d97bacb4e3cdda913acc1cf30a735f3627dac520c1d5d0bcc7c5765661",
    },
    "linux-arm64": {
      manager:
        "45e4cfd1b1d13bf321e14ad0f4a2657faa6d0a5e89b23edddca9aee20dc60c0e",
      archive:
        "423e42ba71f8938a45966236e2b6234be02cb7430728080708751af3a022dde4",
    },
  },
  "5.0.0-next.37": {
    "linux-x86_64": {
      manager:
        "8f8a6d8403fc502dc8582a176ae1975709fd2bcc2af7055ec1d2a3c1c1f3d8d8",
      archive:
        "fea931ab4b89fc1f7a73268c285452f3293bfe945f30e09ceb2185827ac463fe",
    },
    "linux-arm64": {
      manager:
        "314aa3ba57505f37f0d836246000b2ba8706ef85e1486ced1ed211483b83e67c",
      archive:
        "500e72202401460627f0cc4c59837ffeb56c729175243e7c5c63a2649f96c208",
    },
  },
  "5.0.0-next.38": {
    "linux-x86_64": {
      manager:
        "c7ee706ece6768f50279ce5737fb75309ad1906a0364fd3071bee6ed0a63827e",
      archive:
        "5df3743f413bd0ef6df33ae5adb4fac7915c06b4bbe8c298294bb646580b248c",
    },
    "linux-arm64": {
      manager:
        "fa4add6117cde2369f7d9ec2801c310bc7ceecdca1524c6293578dd00900e4b7",
      archive:
        "95b80ff01e1d7c050a22f22b523b5050d856f4a82040d2821d6d19c7d3375061",
    },
  },
  "5.0.0-next.39": {
    "linux-x86_64": {
      manager:
        "66c9fd9927b6d0ec63215ee608ea3dd64ddd3ea071a7d268f60a63824fc6562c",
      archive:
        "39135b9c299ee5c376a7e9cfd3254be9125a1c45fbb2682b46061ff63350d4d7",
    },
    "linux-arm64": {
      manager:
        "0baa981fd1c2b554350e6d9abf87e09ac24c91d0c0c2c5d69891a857555e467f",
      archive:
        "3de1f3aec05d057cd16da5876556cb0ca9b1bc1c65fea5a8ef7ecc0efe9ac00b",
    },
  },
  "5.0.0-next.40": {
    "linux-x86_64": {
      manager:
        "415267f73809e67471ba17b15c901e5a524f71f73624da681ccb3a79dadfc0c5",
      archive:
        "1d1de920f29d9d49feb6333ce3aac362a43806406b0c6c328895ddd449bc345c",
    },
    "linux-arm64": {
      manager:
        "de86ebf5f644c6c8c4d6115f1cd0961c0fccb5c9476602e182fb1ac3ab2d7e55",
      archive:
        "b8f6debc0da2f423991bb60773f4e4563b27f66a065891cf074d7091091c9262",
    },
  },
  "5.0.0-next.41": {
    "linux-x86_64": {
      manager:
        "eec9e4455f16f41144de0be131569b6803450150b2ba5411a5c15cb387a4c775",
      archive:
        "5d2c482b23c4e1d5c777ed297164dcbcff952a50d3784f12986fc5347d7fabe6",
    },
    "linux-arm64": {
      manager:
        "a1014c11036248ad5240c6eb45018013052db6eee306ab9c8d72fb7e100b88b6",
      archive:
        "758938501141e248eb7bc6e0a35c660cb689178d30f18b7d20f649c0dc8f6068",
    },
  },
};

/** The reviewed manager and archive digests of `version` for `platform`. */
export function publishedPins(
  version: string,
  platform: BundlePlatform
): { readonly manager: string; readonly archive: string } | undefined {
  return platform === "darwin-arm64"
    ? PUBLISHED_RELEASES[version]
    : PUBLISHED_LINUX_RELEASES[version]?.[platform];
}

/** A fixed environment for the managers: no token, output path or caller state. */
function managerEnvironment(work: string): Record<string, string> {
  return {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
    HOME: join(work, "home"),
    TMPDIR: join(work, "tmp"),
    LC_ALL: "C",
  };
}

/** Name to sha256 of every regular file directly in `directory`. */
function snapshot(directory: string): Record<string, string> {
  return Object.fromEntries(
    readdirSync(directory, { withFileTypes: true })
      .filter((entry) => entry.isFile())
      .map((entry) => [entry.name, digest(join(directory, entry.name))])
  );
}

/** The newest published prerelease older than `candidate`, or null. */
export function previousPrerelease(
  tags: readonly string[],
  candidate: string
): string | null {
  const older = tags
    .map((tag) => TAG.exec(tag)?.[1])
    .filter(
      (version): version is string =>
        version !== undefined &&
        compareCandidateVersions(version, candidate) < 0
    )
    .sort((a, b) => compareCandidateVersions(a, b));
  return older.at(-1) ?? null;
}

/** The sha256 a `SHA256SUMS`-style file lists for `name`; throws when absent. */
export function listedDigest(sums: string, name: string): string {
  for (const line of sums.split("\n")) {
    const match = /^([0-9a-f]{64}) [ *](.+)$/.exec(line);
    if (match?.[2] === name) {
      return match[1] as string;
    }
  }
  throw new Error(`${name} is not listed in its release's checksums.`);
}

export function archiveName(version: string): string {
  return `hack-${version}-${PLATFORM}-native.tar.gz`;
}

type Step = { readonly ok: boolean; readonly output: string };

function step(
  argv: readonly string[],
  timeoutMs: number,
  env?: Record<string, string>
): Step {
  const result = Bun.spawnSync([...argv], {
    ...(env ? { env } : {}),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: timeoutMs,
    killSignal: "SIGKILL",
  });
  const output =
    `${result.stdout.toString()}${result.stderr.toString()}`.trim();
  return {
    ok: result.exitCode === 0 && result.exitedDueToTimeout !== true,
    output:
      result.exitedDueToTimeout === true
        ? `${argv[0]} did not finish within ${timeoutMs} ms`
        : output,
  };
}

function required(step: Step, what: string): string {
  if (!step.ok) {
    throw new Error(`${what} failed: ${step.output}`);
  }
  return step.output;
}

type LinuxPins = typeof PUBLISHED_LINUX_RELEASES;

/**
 * Which Linux leg the gate runs, decided from reviewed history.
 *
 * - `fresh`: no Linux release is in reviewed history (`history` is empty) and
 *   the previous release has no Linux manager asset. Nothing can be upgraded.
 * - `upgrade`: the previous release is pinned for this platform and has its
 *   Linux manager asset.
 *
 * Everything else refuses. In particular a missing asset is never read as
 * "Linux has not shipped yet": once any Linux release is pinned, a previous
 * release without a pin, or a pinned one whose asset is gone, fails the gate.
 * A previous release that has Linux assets but no pin fails too, whatever the
 * history holds, so the pin chore cannot be skipped after the first release.
 */
export function linuxGateDecision(opts: {
  readonly previous: string | null;
  readonly platform: (typeof LINUX_BUNDLE_PLATFORMS)[number];
  /** Whether the previous release lists this platform's manager asset. */
  readonly previousHasManagerAsset: boolean;
  readonly history?: LinuxPins;
}):
  | { readonly leg: "fresh" }
  | {
      readonly leg: "upgrade";
      readonly previous: string;
      readonly pins: { readonly manager: string; readonly archive: string };
    } {
  const history = opts.history ?? PUBLISHED_LINUX_RELEASES;
  const where =
    "PUBLISHED_LINUX_RELEASES in scripts/check-prerelease-upgrade.ts";
  const pins =
    opts.previous === null
      ? undefined
      : history[opts.previous]?.[opts.platform];
  if (opts.previous !== null && pins !== undefined) {
    if (!opts.previousHasManagerAsset) {
      throw new Error(
        `${opts.previous} is a reviewed ${opts.platform} release (${where}) but its ${managerAssetName(opts.platform)} asset is missing. A published Linux install cannot be upgraded without it; restore the release's assets or resolve this in review. The gate does not fall back to a fresh install.`
      );
    }
    return { leg: "upgrade", previous: opts.previous, pins };
  }
  if (opts.previousHasManagerAsset) {
    throw new Error(
      `${String(opts.previous)} has ${opts.platform} assets but is not pinned (${where}); add its published manager and archive digests in review before this gate runs it.`
    );
  }
  const reviewed = Object.keys(history).sort((a, b) =>
    compareCandidateVersions(a, b)
  );
  if (reviewed.length > 0) {
    throw new Error(
      `Linux releases are in reviewed history (${where}, latest ${reviewed.at(-1)}), but the previous prerelease ${String(opts.previous)} has no reviewed ${opts.platform} pin and no ${opts.platform} assets. That is not a first Linux release; pin the previous release or resolve the missing assets in review.`
    );
  }
  return { leg: "fresh" };
}

/**
 * The Linux gate when no published Linux install precedes the candidate:
 * install the candidate into a fresh channel with its own manager and take it
 * through every selection change a user can make, ending with an uninstall
 * that leaves no channel root. `manager` and `archive` are the gate's copies.
 */
export function freshChannelLeg(opts: {
  readonly work: string;
  readonly manager: string;
  readonly archive: string;
  readonly checksum: string;
  readonly version: string;
}): void {
  const env = managerEnvironment(opts.work);
  for (const directory of [env.HOME, env.TMPDIR]) {
    mkdirSync(directory as string, { mode: 0o700, recursive: true });
  }
  const root = join(opts.work, "channel");
  const launcher = join(root, "bin/hack-next");
  const selected = (output: string): unknown =>
    (JSON.parse(output.split("\n").at(-1) ?? "") as { selected?: unknown })
      .selected;
  chmodSync(opts.manager, 0o700);
  required(
    step(
      [
        opts.manager,
        "--root",
        root,
        "install",
        "--version",
        opts.version,
        "--archive",
        opts.archive,
        "--sha256",
        opts.checksum,
      ],
      600_000,
      env
    ),
    `Installing ${opts.version} into a fresh channel`
  );
  const manager = (args: readonly string[], want: string | null) => {
    const what = `hack-next --manager ${args.join(" ")}`;
    const output = required(
      step([launcher, "--manager", ...args], 600_000, env),
      what
    );
    if (selected(output) !== want) {
      throw new Error(
        `${what} left ${String(selected(output))} selected, not ${String(want)}.`
      );
    }
  };
  manager(["status"], opts.version);
  const reported = required(
    step([launcher, "--version"], 120_000, env),
    "hack-next --version"
  );
  if (reported !== `hack v${opts.version}`) {
    throw new Error(`The installed candidate reports "${reported}".`);
  }
  manager(["stable"], null);
  manager(["select", "--version", opts.version], opts.version);
  manager(["stable"], null);
  manager(["rollback"], opts.version);
  const removed = JSON.parse(
    required(
      step([launcher, "--manager", "uninstall", "--apply"], 600_000, env),
      "hack-next --manager uninstall --apply"
    )
  ) as { applied?: unknown; to?: unknown };
  if (
    removed.applied !== true ||
    typeof removed.to !== "string" ||
    readdirSync(opts.work).includes("channel") ||
    !readdirSync(opts.work).includes(removed.to.split("/").at(-1) ?? "")
  ) {
    throw new Error(
      "Uninstall did not move the whole channel to its retained sibling."
    );
  }
}

/** Check that the new manager kept both choices and can switch between them. */
function verifyUpgradeSelection(opts: {
  readonly root: string;
  readonly env: Record<string, string>;
  readonly candidate: string;
  readonly previous: string;
}): void {
  const { root, env, candidate, previous } = opts;
  const check = (args: readonly string[], selected: string, other: string) => {
    const output = required(
      step([join(root, "bin/hack-next"), "--manager", ...args], 600_000, env),
      `Checking upgrade with ${args.join(" ")}`
    );
    const state: unknown = JSON.parse(output.split("\n").at(-1) ?? "");
    if (
      !state ||
      typeof state !== "object" ||
      !("selected" in state && state.selected === selected) ||
      !("previous" in state && state.previous === other) ||
      !("installed" in state && Array.isArray(state.installed)) ||
      !state.installed.includes(selected) ||
      !state.installed.includes(other)
    ) {
      throw new Error(
        `Expected ${args[0]} to select ${selected} and retain ${other} for rollback.`
      );
    }
  };
  check(["status"], candidate, previous);
  check(["rollback"], previous, candidate);
  check(["select", "--version", candidate], candidate, previous);
}

/**
 * The upgrade itself, on any platform: install the previous release into a
 * fresh channel with its own manager, then upgrade it to the candidate with
 * the documented command, which runs the retained previous manager. Returns
 * the gate's exit code. `unchanged` must throw if the candidate assets that
 * will be uploaded changed. Every file here is already verified by the caller.
 */
export function upgradeLeg(opts: {
  readonly work: string;
  readonly platform: BundlePlatform;
  readonly previous: string;
  readonly previousManager: string;
  readonly previousArchive: string;
  readonly previousSum: string;
  readonly candidate: string;
  readonly candidateManager: string;
  readonly candidateArchive: string;
  readonly candidateSum: string;
  readonly unchanged: () => void;
  readonly acceptManagerStep: boolean;
}): number {
  const {
    work,
    platform,
    previous,
    previousManager,
    previousArchive,
    previousSum,
    candidate,
    candidateManager,
    candidateArchive,
    candidateSum,
    unchanged,
  } = opts;
  const env = managerEnvironment(work);
  mkdirSync(env.HOME as string, { mode: 0o700 });
  mkdirSync(env.TMPDIR as string, { mode: 0o700 });
  const root = join(work, "channel");
  required(
    step(
      [
        previousManager,
        "--root",
        root,
        "install",
        "--version",
        previous,
        "--archive",
        previousArchive,
        "--sha256",
        previousSum,
      ],
      600_000,
      env
    ),
    `Installing ${previous} with its own manager`
  );
  const upgrade = () =>
    step(
      [
        join(root, "bin/hack-next"),
        "--manager",
        "upgrade",
        "--version",
        candidate,
        "--archive",
        candidateArchive,
        "--sha256",
        candidateSum,
      ],
      600_000,
      env
    );
  const direct = upgrade();
  if (direct.ok) {
    verifyUpgradeSelection({ root, env, candidate, previous });
    unchanged();
    console.log(
      `The ${previous} manager upgrades its channel to ${candidate} with the documented command.`
    );
    return 0;
  }
  console.error(
    `The ${previous} manager cannot upgrade its channel to ${candidate}: ${direct.output}`
  );
  unchanged();
  chmodSync(candidateManager, 0o700);
  const takeover = step(
    [candidateManager, "--root", root, "upgrade-manager"],
    600_000,
    env
  );
  const retried = takeover.ok ? upgrade() : null;
  if (!(takeover.ok && retried?.ok)) {
    unchanged();
    console.error(
      `The documented upgrade-manager step does not work either: ${takeover.ok ? retried?.output : takeover.output}`
    );
    return 1;
  }
  // A retry could also mask an unrelated failure. Match the pinned manager's
  // entire diagnostic, including the host's manager and checksum filenames.
  if (
    previous !== "5.0.0-next.38" ||
    direct.output !==
      `hack-next: ${newerReleaseMemberMessage("hack-cli-compat", platform)}`
  ) {
    unchanged();
    console.error(
      "The retry succeeded, but the direct upgrade failed for an unexpected reason. Review the original failure."
    );
    return 1;
  }
  verifyUpgradeSelection({ root, env, candidate, previous });
  unchanged();
  if (opts.acceptManagerStep) {
    console.log(
      `Accepted: ${previous} users must run the ${candidate} standalone manager's upgrade-manager first; the release notes must say so.`
    );
    return 0;
  }
  console.error(
    `The documented upgrade-manager step works. Review the release notes for ${previous} users and select accept_compat_manager_step to accept this transition.`
  );
  return 1;
}

async function main(): Promise<number> {
  const candidate = process.env.HACK_PRERELEASE_VERSION ?? "";
  const output = process.env.HACK_PRERELEASE_OUTPUT ?? "";
  candidateVersion(candidate);
  if (!output) {
    throw new Error("HACK_PRERELEASE_OUTPUT is required.");
  }
  const platform = hostBundlePlatform();
  if (platform === null) {
    throw new Error(UNSUPPORTED_HOST);
  }
  const linux = composeOnly(platform);
  // The names below are the host platform's; on macOS they are the constants
  // this gate has always used.
  const MANAGER_ASSET = managerAssetName(platform);
  const archiveName = (version: string) => bundleArchiveName(version, platform);
  const SUMS = linux ? LINUX_SUMS : "SHA256SUMS";
  const INSTALLER_SUMS = linux ? LINUX_SUMS : "INSTALLER-SHA256SUMS";
  const tags = required(
    step(
      [
        "gh",
        "api",
        "--paginate",
        `repos/${REPOSITORY}/releases`,
        "--jq",
        ".[] | select(.draft | not) | .tag_name",
      ],
      120_000
    ),
    "Listing published releases"
  ).split("\n");
  const previous = previousPrerelease(tags, candidate);
  if (previous === null && !linux) {
    console.log(
      `No published prerelease precedes ${candidate}; nothing to upgrade.`
    );
    return 0;
  }
  // Managers refuse a path that is not canonical; macOS tmpdir() is /var/...,
  // a link to /private/var.
  const work = realpathSync(mkdtempSync(join(tmpdir(), "hack-upgrade-gate-")));
  try {
    // Linux: reviewed history decides the leg. The asset list is read only to
    // refuse inconsistencies with it, never to conclude that Linux is new.
    const decision =
      platform === "darwin-arm64"
        ? null
        : linuxGateDecision({
            previous,
            platform,
            previousHasManagerAsset:
              previous !== null &&
              required(
                step(
                  [
                    "gh",
                    "api",
                    `repos/${REPOSITORY}/releases/tags/v${previous}`,
                    "--jq",
                    ".assets[].name",
                  ],
                  120_000
                ),
                `Listing the assets of ${previous}`
              )
                .split("\n")
                .includes(MANAGER_ASSET),
          });
    if (decision?.leg === "fresh") {
      const before = snapshot(output);
      const copies = join(work, "candidate");
      mkdirSync(copies, { mode: 0o700 });
      for (const name of [MANAGER_ASSET, archiveName(candidate)]) {
        copyFileSync(join(output, name), join(copies, name));
      }
      freshChannelLeg({
        work,
        manager: join(copies, MANAGER_ASSET),
        archive: join(copies, archiveName(candidate)),
        checksum: digest(join(copies, archiveName(candidate))),
        version: candidate,
      });
      if (JSON.stringify(snapshot(output)) !== JSON.stringify(before)) {
        throw new Error(
          "The candidate assets changed while the upgrade gate ran; do not publish them."
        );
      }
      console.log(
        `No ${platform} release is in reviewed history (PUBLISHED_LINUX_RELEASES is empty) and ${previous === null ? "no published prerelease precedes this one" : `the previous prerelease ${previous} has no ${platform} assets`}, so no published ${platform} install precedes ${candidate}: there is nothing to upgrade. Instead ${candidate} was installed into a fresh channel, deselected, selected, rolled back and uninstalled with its own manager.`
      );
      return 0;
    }
    if (previous === null) {
      throw new Error("No previous prerelease.");
    }
    const assets = join(work, "previous");
    required(
      step(
        [
          "gh",
          "release",
          "download",
          `v${previous}`,
          "--repo",
          REPOSITORY,
          "--dir",
          assets,
          "--pattern",
          MANAGER_ASSET,
          "--pattern",
          INSTALLER_SUMS,
          "--pattern",
          archiveName(previous),
          "--pattern",
          SUMS,
        ],
        600_000
      ),
      `Downloading ${previous}`
    );
    const previousManager = join(assets, MANAGER_ASSET);
    const previousArchive = join(assets, archiveName(previous));
    const sums = (name: string) => Bun.file(join(assets, name)).text();
    // The release's own checksum files are only a consistency check: they
    // live beside the assets. Execution needs this release's reviewed pins.
    const pins =
      decision?.leg === "upgrade"
        ? decision.pins
        : publishedPins(previous, platform);
    if (pins === undefined) {
      throw new Error(
        `${previous} is not pinned (${linux ? `PUBLISHED_LINUX_RELEASES, ${platform},` : "PUBLISHED_RELEASES"} in scripts/check-prerelease-upgrade.ts); add its published manager and archive digests in review before this gate runs it.`
      );
    }
    const managerDigest = digest(previousManager);
    if (
      managerDigest !== pins.manager ||
      !REVIEWED_PREDECESSORS.includes(managerDigest) ||
      listedDigest(await sums(INSTALLER_SUMS), MANAGER_ASSET) !== pins.manager
    ) {
      throw new Error(
        `${previous}'s manager does not match its pin or is not a reviewed predecessor (REVIEWED_PREDECESSORS in scripts/installer/channel.ts).`
      );
    }
    const previousSum = pins.archive;
    if (
      digest(previousArchive) !== previousSum ||
      listedDigest(await sums(SUMS), archiveName(previous)) !== previousSum
    ) {
      throw new Error(`${previous}'s archive does not match its pin.`);
    }
    chmodSync(previousManager, 0o700);
    // Run the candidate from copies, and prove afterwards that nothing the gate
    // ran changed the assets that will be uploaded.
    const before = snapshot(output);
    const copies = join(work, "candidate");
    mkdirSync(copies, { mode: 0o700 });
    for (const name of [MANAGER_ASSET, archiveName(candidate)]) {
      copyFileSync(join(output, name), join(copies, name));
    }
    const candidateManager = join(copies, MANAGER_ASSET);
    const candidateArchive = join(copies, archiveName(candidate));
    // The Linux build job gates its own package directory, which has no
    // checksum file yet: the macOS job writes SHA256SUMS-linux afterwards.
    const candidateSum = linux
      ? digest(join(output, archiveName(candidate)))
      : listedDigest(
          await Bun.file(join(output, SUMS)).text(),
          archiveName(candidate)
        );
    if (digest(candidateArchive) !== candidateSum) {
      throw new Error("The candidate archive does not match its checksums.");
    }
    const unchanged = () => {
      if (JSON.stringify(snapshot(output)) !== JSON.stringify(before)) {
        throw new Error(
          "The candidate assets changed while the upgrade gate ran; do not publish them."
        );
      }
    };
    return upgradeLeg({
      work,
      platform,
      previous,
      previousManager,
      previousArchive,
      previousSum,
      candidate,
      candidateManager,
      candidateArchive,
      candidateSum,
      unchanged,
      acceptManagerStep:
        process.env.HACK_PRERELEASE_ACCEPT_MANAGER_STEP === "1",
    });
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  process.exit(await main());
}

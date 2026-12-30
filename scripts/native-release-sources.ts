import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadVmmRecipe } from "./build-vmm-provider-archive.ts";
import { type TarEntry, writeTar } from "./lib/deterministic-tar.ts";
import { PINNED_VMM_PROVIDER_SOURCE } from "./prepare-vmm-provider-archive.ts";

const directory = join(
  import.meta.dir,
  "../packages/runtime-core/provider-patches"
);
export const SOURCE_ASSET = "hack-native-sources.tar";
export const NOTICES = "THIRD-PARTY-NOTICES.txt";
const lock = "native-sources.lock";
const license = readFileSync(join(import.meta.dir, "../LICENSE"));
const recipe = loadVmmRecipe();
const firmware = recipe.libkrunfw;
const provider = PINNED_VMM_PROVIDER_SOURCE;
const kernel = "linux-6.18.60.tar.xz";

function digest(bytes: Uint8Array) {
  return new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
}

export function checkDigest(name: string, bytes: Uint8Array, expected: string) {
  const actual = digest(bytes);
  if (actual !== expected) {
    throw new Error(
      `Native release SHA-256 mismatch for ${name}: ${actual}, expected ${expected}`
    );
  }
}

interface Input {
  name: string;
  sha256: string;
  url: string;
  notice?: string;
}

function inputs(): Input[] {
  return readFileSync(join(directory, lock), "utf8")
    .trim()
    .split("\n")
    .map((line) => {
      const [sha256, name, url, notice] = line.split(" ");
      if (!(name && sha256 && url?.startsWith("https://"))) {
        throw new Error(`Invalid source pin: ${line}`);
      }
      return { sha256, name, url, notice };
    });
}

/** Read a named member to stdout. No archive paths are written to disk. */
function member(path: string, name: string) {
  const result = Bun.spawnSync(["tar", "-xOf", path, name], {
    timeout: 60_000,
  });
  if (result.exitCode !== 0 || !result.stdout.length) {
    throw new Error(`Missing archive member: ${name}`);
  }
  return result.stdout;
}

export function packageNotices(
  database: string,
  urls: ReadonlyMap<string, string>
) {
  return database
    .trim()
    .split("\n\n")
    .map((record) => {
      const fields = new Map(
        record.split("\n").map((line) => [line[0], line.slice(2)])
      );
      const name = fields.get("P");
      const version = fields.get("V");
      const terms = fields.get("L");
      const origin = fields.get("o");
      const revision = fields.get("c");
      const url = urls.get(`${origin}.aports.tar.gz`);
      if (
        !(
          name &&
          version &&
          terms &&
          origin &&
          revision &&
          url?.includes(`/archive/${revision}/`)
        )
      ) {
        throw new Error(`Missing or mismatched Alpine source for ${name}`);
      }
      return `${name} ${version} | ${terms} | ${url}`;
    })
    .join("\n");
}

function inventory(root: string, pins: Input[]) {
  const native = join(root, "assets/native");
  const { storageTemplate, overlayTemplate } = provider.members;
  const templates = [storageTemplate, overlayTemplate].map(
    ({ path, sha256 }) => {
      checkDigest(path, readFileSync(join(native, path)), sha256);
      return `${path} | ${provider.releaseTag} | ${sha256} | ${provider.url}`;
    }
  );
  const guest = join(native, "agent-rootfs.tar.gz");
  const database = member(
    guest,
    "agent-rootfs/lib/apk/db/installed"
  ).toString();
  const urls = new Map(pins.map((pin) => [pin.name, pin.url]));
  const packages = packageNotices(database, urls);
  const krun = urls.get("libkrun.tar.gz");
  const fw = urls.get("libkrunfw.tar.gz");
  if (
    !(
      krun?.endsWith(recipe.libkrun.commit) &&
      fw?.endsWith(firmware.upstream_reference_commit) &&
      urls.has(kernel)
    )
  ) {
    throw new Error("Native source pins do not match the provider recipe");
  }
  return `Hack native VM third-party notices
See ${SOURCE_ASSET} for the source archives, Alpine build recipes and patches.
SHA256SUMS covers every input. ${lock} lists download URLs and license members.

libkrun 2.0.0-dev | Apache-2.0 | ${krun}
Hack changes the vsock shutdown drain. Applied patches: ${recipe.libkrun.patches.join(", ")}
libkrunfw ABI 5 (reference 5.5.0) | LGPL-2.1-only, kernel patches GPL-2.0-only | ${fw}
Linux 6.18.60 | GPL-2.0-only | ${urls.get(kernel)}
RELEASE BLOCKER: Firmware and kernel source correspondence remains unverified.
${firmware.remaining_gap}

Storage templates (empty ext4 filesystems, only lost+found, no package payload)
${templates.join("\n")}

Alpine Linux ${member(guest, "agent-rootfs/etc/alpine-release").toString().trim()} | per-package licenses as recorded by apk
Public-Domain is a declaration. Alpine labels blkid LGPL-1.0-only, an unresolved label.
See util-linux misc-utils/blkid.c and COPYING. No license version is inferred.
${packages}

Docker, Caddy, BuildKit, Buildx and the network tool downloads in provider-pins.json
are fetched separately. The inventory above covers packages in the shipped guest.\n`;
}

export function sourceArchive(files: ReadonlyMap<string, Uint8Array>) {
  const entries: TarEntry[] = [];
  const sums: string[] = [];
  for (const [path, data] of files) {
    sums.push(`${digest(data)}  ${path}\n`);
    entries.push({
      path,
      data,
      type: "file",
      linkname: "",
      mtime: 0,
      mode: 0o644,
    });
  }
  entries.push({
    path: "SHA256SUMS",
    data: Buffer.from(sums.join("")),
    type: "file",
    linkname: "",
    mtime: 0,
    mode: 0o644,
  });
  // Inputs are already compressed. Keep the outer tar byte-identical across hosts.
  return writeTar(entries, 0);
}

function fetchInput(pin: Input, cache: string) {
  const path = join(cache, pin.name);
  const result = Bun.spawnSync(
    [
      "curl",
      "--fail",
      "--silent",
      "--show-error",
      "--location",
      "--proto",
      "=https",
      "--proto-redir",
      "=https",
      "--tlsv1.2",
      "--retry",
      "3",
      "--max-time",
      "180",
      "--output",
      path,
      pin.url,
    ],
    { stderr: "inherit", timeout: 750_000 }
  );
  if (result.exitCode !== 0) {
    throw new Error(`Cannot fetch ${pin.name}`);
  }
  return path;
}

export function assembleSources(
  root: string,
  resolveInput: (pin: Input) => string
) {
  const pins = inputs();
  const files = new Map<string, Uint8Array>();
  const texts = [inventory(root, pins)];
  for (const pin of pins) {
    const path = resolveInput(pin);
    const bytes = readFileSync(path);
    checkDigest(pin.name, bytes, pin.sha256);
    files.set(pin.name, bytes);
    if (pin.name.endsWith(".txt")) {
      texts.push(pin.name, bytes.toString());
    }
    if (pin.notice) {
      texts.push(pin.notice, member(path, pin.notice).toString());
    }
  }
  for (const name of [lock, "hack-vmm.json", ...recipe.libkrun.patches]) {
    files.set(name, readFileSync(join(directory, name)));
  }
  const notices = Buffer.from(texts.join("\n\n"));
  files.set(NOTICES, notices);
  return { notices, archive: sourceArchive(files) };
}

// Independent of the release runner and its generated checksums. Review both
// outputs when updating any source, guest package, template or provider patch.
const reviewed = {
  notices: "5da94855d3192798f4f5be896f966d168bb00b447dd36c46f9f8fdf7f66c468e",
  archive: "9aab5ef0316e338d0909386fef7f52af2c0f7282862f32e5a298531f6d0bd40b",
};

export function verifyNativeSources(opts: {
  source: string;
  bundle: string;
  stableVersion?: string;
  pins?: typeof reviewed;
}) {
  const pins = opts.pins ?? reviewed;
  checkDigest(SOURCE_ASSET, readFileSync(opts.source), pins.archive);
  const read = (name: string) =>
    opts.stableVersion
      ? member(opts.bundle, `hack-${opts.stableVersion}-release/${name}`)
      : readFileSync(join(opts.bundle, name));
  checkDigest(NOTICES, read(NOTICES), pins.notices);
  checkDigest("LICENSE", read("LICENSE"), digest(license));
}

export function buildNativeSources(bundle: string, output: string) {
  const cache = mkdtempSync(join(tmpdir(), "native-sources-"));
  try {
    const { notices, archive } = assembleSources(bundle, (pin) =>
      fetchInput(pin, cache)
    );
    const source = join(output, SOURCE_ASSET);
    writeFileSync(source, archive);
    writeFileSync(join(bundle, NOTICES), notices);
    writeFileSync(join(bundle, "LICENSE"), license);
    verifyNativeSources({ bundle, source });
    console.warn(
      `Firmware source correspondence remains unverified. ${firmware.remaining_gap}`
    );
  } finally {
    rmSync(cache, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [bundle, output] = Bun.argv.slice(2);
  if (!(bundle && output)) {
    throw new Error("Expected VMM bundle and source output directory");
  }
  buildNativeSources(bundle, output);
}

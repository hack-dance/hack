import { expect, test } from "bun:test";
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readTar } from "../scripts/lib/deterministic-tar.ts";
import {
  FIRMWARE_LIBRARY,
  fetchInput,
  inputs,
  NOTICES,
  packageNotices,
  SOURCE_ASSET,
  sourceArchive,
  verifyNativeSources,
} from "../scripts/native-release-sources.ts";

import { stagePrereleaseSources } from "../scripts/prerelease-plan.ts";

import { fixtureFirmware } from "./helpers/firmware.ts";

const sha = (bytes: Uint8Array) =>
  new Bun.CryptoHasher("sha256").update(bytes).digest("hex");

function unexpectedDownload(): never {
  throw new Error("Unexpected aports download");
}

test("only the locked Alpine GitLab archives are vendored and match their pins", () => {
  const directory = join(
    import.meta.dir,
    "../packages/runtime-core/provider-patches/native-sources"
  );
  const vendored: string[] = [];
  for (const pin of inputs()) {
    if (new URL(pin.url).hostname === "gitlab.alpinelinux.org") {
      vendored.push(pin.name);
      const { path, bytes } = fetchInput(pin, unexpectedDownload);
      expect(path).toBe(join(directory, pin.name));
      expect(sha(bytes)).toBe(pin.sha256);
    } else {
      const download = () => {
        throw new Error(`Downloading ${pin.url}`);
      };
      expect(() => fetchInput(pin, download)).toThrow(`Downloading ${pin.url}`);
    }
  }
  expect(readdirSync(directory).sort()).toEqual(vendored.sort());
});

test("missing or modified aports archives fail without a network fallback", () => {
  const directory = mkdtempSync(join(tmpdir(), "hack-aports-"));
  try {
    const pin = {
      name: "test.aports.tar.gz",
      sha256: sha(Buffer.from("original")),
      url: "https://gitlab.alpinelinux.org/alpine/aports/-/archive/test",
    };
    const read = () => fetchInput(pin, unexpectedDownload, directory);
    expect(read).toThrow("ENOENT");
    writeFileSync(join(directory, pin.name), "changed");
    expect(read).toThrow(`SHA-256 mismatch for ${pin.name}`);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

function fixturePins(archive: Uint8Array, notices: Uint8Array) {
  return {
    archive: sha(archive),
    notices: sha(notices),
    payload: sha(Buffer.from("fixture firmware")),
  };
}

function installFirmware(bundle: string) {
  const dir = join(bundle, "assets/native");
  mkdirSync(dir, { recursive: true });
  const path = join(dir, FIRMWARE_LIBRARY);
  writeFileSync(path, fixtureFirmware());
  return path;
}

test("split APK packages retain version and license and require the exact origin revision", () => {
  const db =
    "P:tool-libs\nV:1.2-r0\nL:MIT AND GPL-2.0-only\no:tool\nc:abc\nF:lib\nR:file\n\nP:tool\nV:1.2-r0\nL:MIT\no:tool\nc:abc\n";
  const url = "https://example.org/archive/abc/tool.tar.gz";
  const urls = new Map([["tool.aports.tar.gz", url]]);
  expect(packageNotices(db, urls)).toBe(
    `tool-libs 1.2-r0 | MIT AND GPL-2.0-only | ${url}\ntool 1.2-r0 | MIT | ${url}`
  );
  expect(() => packageNotices(db.replace("c:abc", "c:ab"), urls)).toThrow(
    "mismatched Alpine source"
  );
  expect(() => packageNotices(db, new Map())).toThrow("tool-libs");
});

test("the source tar covers the source, patch and notices and rejects changed bytes even with fresh internal checksums", () => {
  const bundle = mkdtempSync(join(tmpdir(), "hack-notices-"));
  try {
    const source = join(bundle, "sources.tar");
    const notices = Buffer.from("fixture license");
    const files = new Map([
      ["source", Buffer.from("abc")],
      ["fix.patch", Buffer.from("patch")],
      [NOTICES, notices],
    ]);
    const archive = sourceArchive(files);
    const sums = readTar(archive).find((entry) => entry.path === "SHA256SUMS");
    expect(Buffer.from(sums?.data ?? []).toString()).toBe(
      [...files].map(([name, data]) => `${sha(data)}  ${name}\n`).join("")
    );
    const pins = fixturePins(archive, notices);
    const verify = () => verifyNativeSources({ source, bundle, pins });
    copyFileSync("LICENSE", join(bundle, "LICENSE"));
    writeFileSync(source, archive);
    expect(verify).toThrow(NOTICES);
    writeFileSync(join(bundle, NOTICES), notices);
    expect(verify).toThrow(FIRMWARE_LIBRARY);
    const library = installFirmware(bundle);
    verify();
    writeFileSync(library, fixtureFirmware("swapped kernel"));
    expect(verify).toThrow(FIRMWARE_LIBRARY);
    writeFileSync(library, fixtureFirmware());
    writeFileSync(join(bundle, NOTICES), "stale");
    expect(verify).toThrow("mismatch");
    writeFileSync(join(bundle, NOTICES), notices);
    files.delete("fix.patch");
    writeFileSync(source, sourceArchive(files));
    expect(verify).toThrow("mismatch");
    unlinkSync(source);
    expect(verify).toThrow("sources.tar");
  } finally {
    rmSync(bundle, { recursive: true, force: true });
  }
});

test("preview publication stages the verified source asset only with matching VMM records", async () => {
  const temp = mkdtempSync(join(tmpdir(), "hack-preview-"));
  try {
    const output = join(temp, "out");
    const bundle = join(temp, "sources/vmm");
    mkdirSync(bundle, { recursive: true });
    mkdirSync(output);
    const notices = Buffer.from("preview notices");
    const archive = sourceArchive(new Map([[NOTICES, notices]]));
    const pins = fixturePins(archive, notices);
    const stage = () => stagePrereleaseSources({ temp, output, pins });
    await expect(
      stagePrereleaseSources({ temp: "", output, pins })
    ).rejects.toThrow("RUNNER_TEMP");
    await expect(stage()).rejects.toThrow(SOURCE_ASSET);
    copyFileSync("LICENSE", join(bundle, "LICENSE"));
    writeFileSync(join(temp, "sources", SOURCE_ASSET), archive);
    await expect(stage()).rejects.toThrow(NOTICES);
    writeFileSync(join(bundle, NOTICES), notices);
    await expect(stage()).rejects.toThrow(FIRMWARE_LIBRARY);
    installFirmware(bundle);
    expect(await stage()).toBe(SOURCE_ASSET);
    expect(sha(readFileSync(join(output, SOURCE_ASSET)))).toBe(pins.archive);
    writeFileSync(join(temp, "sources", SOURCE_ASSET), "tampered");
    await expect(stage()).rejects.toThrow("mismatch");
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

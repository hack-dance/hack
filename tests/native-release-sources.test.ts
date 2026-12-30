import { expect, test } from "bun:test";
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readTar } from "../scripts/lib/deterministic-tar.ts";
import {
  NOTICES,
  packageNotices,
  SOURCE_ASSET,
  sourceArchive,
  verifyNativeSources,
} from "../scripts/native-release-sources.ts";

import { stagePrereleaseSources } from "../scripts/prerelease-plan.ts";

const sha = (bytes: Uint8Array) =>
  new Bun.CryptoHasher("sha256").update(bytes).digest("hex");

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
    const pins = { archive: sha(archive), notices: sha(notices) };
    const verify = () => verifyNativeSources({ source, bundle, pins });
    copyFileSync("LICENSE", join(bundle, "LICENSE"));
    writeFileSync(source, archive);
    expect(verify).toThrow(NOTICES);
    writeFileSync(join(bundle, NOTICES), notices);
    verify();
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
    const pins = { archive: sha(archive), notices: sha(notices) };
    const stage = () => stagePrereleaseSources({ temp, output, pins });
    await expect(
      stagePrereleaseSources({ temp: "", output, pins })
    ).rejects.toThrow("RUNNER_TEMP");
    await expect(stage()).rejects.toThrow(SOURCE_ASSET);
    copyFileSync("LICENSE", join(bundle, "LICENSE"));
    writeFileSync(join(temp, "sources", SOURCE_ASSET), archive);
    await expect(stage()).rejects.toThrow(NOTICES);
    writeFileSync(join(bundle, NOTICES), notices);
    expect(await stage()).toBe(SOURCE_ASSET);
    expect(sha(readFileSync(join(output, SOURCE_ASSET)))).toBe(pins.archive);
    writeFileSync(join(temp, "sources", SOURCE_ASSET), "tampered");
    await expect(stage()).rejects.toThrow("mismatch");
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

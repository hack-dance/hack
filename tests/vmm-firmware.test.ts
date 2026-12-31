import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  deterministicGzip,
  writeTar,
} from "../scripts/lib/deterministic-tar.ts";
import { firmwarePayload } from "../scripts/lib/vmm-firmware.ts";
import {
  FIRMWARE_LIBRARY,
  verifyPreviewFirmware,
} from "../scripts/native-release-sources.ts";
import { fixtureFirmware } from "./helpers/firmware.ts";

test("the kernel payload includes trailing padding but excludes the signature", () => {
  const bytes = Buffer.concat([
    fixtureFirmware("arm64\0\0"),
    Buffer.from("signature"),
  ]);
  expect(firmwarePayload(bytes)).toEqual(Buffer.from("arm64\0\0"));
  expect(() => firmwarePayload(bytes.subarray(0, 30))).toThrow(
    "kernel section"
  );
});

test.each([
  ["not a Mach-O", 0, 0],
  ["Intel CPU", 4, 0x01_00_00_07],
  ["executable", 12, 2],
  ["missing command", 16, 0],
  ["unbounded load commands", 20, 0xff_ff_ff_ff],
  ["zero size command", 36, 0],
  ["unaligned command", 36, 151],
  ["wrong segment", 40, 0],
  ["no section", 96, 0],
  ["wrong section", 104, 0],
  ["wrong segment in section", 120, 0],
  ["different virtual address", 136, 1],
  ["payload outside segment", 144, 0x80_00_00_00],
  ["offset different from segment", 152, 185],
  ["zero-fill section", 168, 1],
] as const)("rejects a library with %s", (_name, offset, value) => {
  const bytes = fixtureFirmware();
  bytes.writeUInt32LE(value, offset);
  expect(() => firmwarePayload(bytes)).toThrow("kernel section");
});

test("rejects duplicate payload segments and truncated segment data", () => {
  const bytes = fixtureFirmware();
  expect(() => firmwarePayload(bytes.subarray(0, -1))).toThrow(
    "kernel section"
  );
  const duplicate = Buffer.concat([bytes.subarray(0, 184), bytes.subarray(32)]);
  duplicate.writeUInt32LE(2, 16);
  duplicate.writeUInt32LE(304, 20);
  for (const start of [32, 184]) {
    duplicate.writeUInt32LE(336, start + 40);
    duplicate.writeUInt32LE(336, start + 120);
  }
  expect(() => firmwarePayload(duplicate)).toThrow("kernel section");
});

test("the preview installer has its own kernel check independent of the VMM bundle", () => {
  const dir = mkdtempSync(join(tmpdir(), "hack-fw-"));
  try {
    const archive = join(dir, "preview.tar.gz");
    const packaging = (path: string) =>
      writeFileSync(
        archive,
        deterministicGzip(
          writeTar(
            [
              {
                path,
                type: "file",
                data: fixtureFirmware(),
                mode: 0o600,
                mtime: 0,
                linkname: "",
              },
            ],
            0
          )
        )
      );
    packaging(`assets/native/${FIRMWARE_LIBRARY}`);
    expect(() => verifyPreviewFirmware(archive)).toThrow(
      "Missing archive member"
    );
    packaging(FIRMWARE_LIBRARY);
    expect(() => verifyPreviewFirmware(archive)).toThrow(
      `mismatch for ${FIRMWARE_LIBRARY}`
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

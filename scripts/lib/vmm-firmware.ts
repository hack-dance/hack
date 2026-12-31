// Distribution signing changes the Mach-O file but leaves the kernel bytes intact.
// Read the file-backed section on macOS and Linux without loading the library.
export const KERNEL_PAYLOAD_SHA256 =
  "ff2ff90bf2a391f6af0e71e7f9aa80212ba707c759071ec2cdedc0dded803be9";
const SEGMENT_64 = 0x19;
const DATA = "__DATA".padEnd(16, "\0");
const SECTION = "__data".padEnd(16, "\0");

function requireLayout(ok: boolean): asserts ok {
  if (!ok) {
    throw new Error("Invalid Apple Silicon libkrunfw kernel section");
  }
}

/**
 * Extract the single __DATA,__data section of the generated thin ARM64 dylib.
 * The caller verifies its digest, including page padding and the last zero.
 * Symbol, signature and load checks run separately on the Mac builder.
 */
export function firmwarePayload(bytes: Buffer): Buffer {
  requireLayout(
    bytes.length >= 32 &&
      bytes.readUInt32LE(0) === 0xfe_ed_fa_cf &&
      bytes.readUInt32LE(4) === 0x01_00_00_0c &&
      bytes.readUInt32LE(12) === 6
  );
  const count = bytes.readUInt32LE(16);
  const end = 32 + bytes.readUInt32LE(20);
  requireLayout(count <= 128 && end <= bytes.length);
  let kernel: Buffer | undefined;
  let start = 32;
  for (let i = 0; i < count; i++) {
    requireLayout(start + 8 <= end);
    const cmd = bytes.readUInt32LE(start);
    const size = bytes.readUInt32LE(start + 4);
    requireLayout(size >= 8 && size % 8 === 0 && start + size <= end);
    const entry = bytes.subarray(start, start + size);
    start += size;
    if (cmd !== SEGMENT_64 || entry.toString("latin1", 8, 24) !== DATA) {
      continue;
    }
    requireLayout(
      !kernel &&
        size === 152 &&
        entry.readUInt32LE(64) === 1 &&
        entry.toString("latin1", 72, 88) === SECTION &&
        entry.toString("latin1", 88, 104) === DATA
    );
    const offset = entry.readUInt32LE(120);
    const length = Number(entry.readBigUInt64LE(112));
    const fileSize = Number(entry.readBigUInt64LE(48));
    requireLayout(
      entry.readBigUInt64LE(40) === BigInt(offset) &&
        entry.readBigUInt64LE(24) === entry.readBigUInt64LE(104) &&
        (entry.readUInt32LE(136) & 0xff) === 0 &&
        offset >= end &&
        length > 0 &&
        length <= fileSize &&
        offset + fileSize <= bytes.length
    );
    kernel = bytes.subarray(offset, offset + length);
  }
  requireLayout(start === end && kernel !== undefined);
  return kernel;
}

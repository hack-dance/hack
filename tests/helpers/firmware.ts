// Just the Mach-O header, one segment and one file-backed kernel section.
// These bytes never execute. Tests can append a fake signature after the segment.
export function fixtureFirmware(text = "fixture firmware"): Buffer {
  const payload = Buffer.from(text);
  const header = Buffer.alloc(32);
  const entry = Buffer.alloc(152);
  const offset = header.length + entry.length;
  header.writeUInt32LE(0xfe_ed_fa_cf, 0);
  header.writeUInt32LE(0x01_00_00_0c, 4);
  header.writeUInt32LE(6, 12);
  header.writeUInt32LE(1, 16);
  header.writeUInt32LE(entry.length, 20);
  entry.writeUInt32LE(0x19, 0);
  entry.writeUInt32LE(entry.length, 4);
  entry.write("__DATA", 8);
  entry.writeBigUInt64LE(BigInt(payload.length), 32);
  entry.writeBigUInt64LE(BigInt(offset), 40);
  entry.writeBigUInt64LE(BigInt(payload.length), 48);
  entry.writeUInt32LE(1, 64);
  entry.write("__data", 72);
  entry.write("__DATA", 88);
  entry.writeBigUInt64LE(BigInt(payload.length), 112);
  entry.writeUInt32LE(offset, 120);
  return Buffer.concat([header, entry, payload]);
}

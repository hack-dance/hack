import { dlopen, FFIType, ptr } from "bun:ffi";
import { closeSync, constants, fstatSync, openSync, type Stats } from "node:fs";
import { requireThat } from "./integrity.ts";

/** Darwin sys/attr.h. Request just ATTR_VOL_UUID from the checked directory's
 * mount. The fixed response is a uint32 length and 16 UUID bytes. */
export function darwinVolumeUuid(path: string, info: Stats): string {
  requireThat(process.platform === "darwin", "Expected a macOS volume.");
  const fd = openSync(
    path,
    constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW
  );
  try {
    const opened = fstatSync(fd);
    requireThat(
      opened.dev === info.dev && opened.ino === info.ino,
      "Channel directory changed while reading its volume."
    );
    const library = dlopen("/usr/lib/libSystem.B.dylib", {
      fgetattrlist: {
        args: [
          FFIType.i32,
          FFIType.ptr,
          FFIType.ptr,
          FFIType.u64, // size_t on Darwin arm64
          FFIType.u32,
        ],
        returns: FFIType.i32,
      },
    });
    try {
      // attrlist starts with a uint16 bitmap count and uint16 reserved.
      const request = Buffer.alloc(24);
      request.writeUInt16LE(5);
      request.writeUInt32LE(0x80_04_00_00, 8); // ATTR_VOL_INFO | ATTR_VOL_UUID
      const result = Buffer.alloc(20);
      requireThat(
        library.symbols.fgetattrlist(
          fd,
          ptr(request),
          ptr(result),
          BigInt(result.length),
          0
        ) === 0 && result.readUInt32LE() === result.length,
        "Cannot verify the macOS channel volume UUID."
      );
      return result.subarray(4).toString("hex");
    } finally {
      library.close();
    }
  } finally {
    closeSync(fd);
  }
}

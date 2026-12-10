import { dlopen, FFIType } from "bun:ffi";
import { closeSync, openSync, readSync } from "node:fs";
import { join } from "node:path";
import { Channel } from "../../scripts/installer/channel.ts";

const [root, source, ...args] = Bun.argv.slice(2);
if (!(root && source)) {
  throw new Error("Expected fixture channel and manager paths.");
}
if (args[0] === "--legacy-lease") {
  const library = dlopen(
    process.platform === "darwin" ? "/usr/lib/libSystem.B.dylib" : "libc.so.6",
    { flock: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 } }
  );
  const fd = openSync(join(root, ".manager.lock"), "r+");
  try {
    if (library.symbols.flock(fd, 1 | 4) !== 0) {
      throw new Error("Legacy fixture lease failed");
    }
    process.stdout.write("legacy lease ready\n");
    readSync(0, Buffer.alloc(1), 0, 1, null);
  } finally {
    closeSync(fd);
    library.close();
  }
} else {
  const channel = new Channel(
    root,
    source,
    { signatures: () => {} },
    undefined,
    {
      command: "run",
    }
  );
  const release = channel.lock(true);
  try {
    process.exitCode = await channel.run(args);
  } finally {
    release();
  }
}

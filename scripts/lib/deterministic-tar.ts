/**
 * Deterministic POSIX ustar + gzip reader/writer for Hack's provider archives.
 *
 * Produces reproducible tar.gz archives with entries sorted by path bytes,
 * owner root:root (0:0), fixed mtime, and zero-timestamp gzip headers.
 */

const BLOCK = 512;
const encoder = new TextEncoder();

/** One tar entry (regular file, directory, or symlink). */
export interface TarEntry {
  path: string;
  type: "file" | "directory" | "symlink";
  mode: number;
  mtime: number;
  linkname: string;
  data: Uint8Array;
}

function fail(message: string): never {
  throw new Error(message);
}

function field(header: Uint8Array, offset: number, length: number): string {
  const bytes = header.subarray(offset, offset + length);
  const end = bytes.indexOf(0);
  return new TextDecoder().decode(end === -1 ? bytes : bytes.subarray(0, end));
}

function octal(header: Uint8Array, offset: number, length: number): number {
  if ((header[offset] ?? 0) & 0x80) {
    fail("Base-256 tar numbers are not supported.");
  }
  const text = field(header, offset, length).trim();
  return text === "" ? 0 : Number.parseInt(text, 8);
}

function paxRecords(data: Uint8Array): Map<string, string> {
  const records = new Map<string, string>();
  const text = new TextDecoder().decode(data);
  let index = 0;
  while (index < text.length) {
    const space = text.indexOf(" ", index);
    const length = Number.parseInt(text.slice(index, space), 10);
    if (!(space > index && length > 0)) {
      fail("Malformed pax header.");
    }
    const record = text.slice(space + 1, index + length - 1);
    const equals = record.indexOf("=");
    records.set(record.slice(0, equals), record.slice(equals + 1));
    index += length;
  }
  return records;
}

const KINDS: Readonly<Record<string, TarEntry["type"]>> = {
  "0": "file",
  "\0": "file",
  "5": "directory",
  "2": "symlink",
};

function checkedPath(raw: string): string {
  const path = raw.replace(/\/+$/, "");
  if (path === "" || path.startsWith("/") || path.split("/").includes("..")) {
    fail(`Unsafe tar path ${JSON.stringify(raw)}.`);
  }
  return path;
}

/** Names carried by pax (`x`) or GNU (`L`, `K`) headers for the next entry. */
interface Extended {
  path?: string;
  linkpath?: string;
}

function extend(type: string, data: Uint8Array, extended: Extended): boolean {
  if (type === "x") {
    const records = paxRecords(data);
    extended.path = records.get("path") ?? extended.path;
    extended.linkpath = records.get("linkpath") ?? extended.linkpath;
    return true;
  }
  if (type === "L" || type === "K") {
    const value = new TextDecoder().decode(data).replace(/\0+$/, "");
    if (type === "L") {
      extended.path = value;
    } else {
      extended.linkpath = value;
    }
    return true;
  }
  return false;
}

/** Parse an uncompressed tar stream. Hard links, devices and global headers refuse. */
export function readTar(tar: Uint8Array): TarEntry[] {
  const entries: TarEntry[] = [];
  let offset = 0;
  let extended: Extended = {};
  while (offset + BLOCK <= tar.length) {
    const header = tar.subarray(offset, offset + BLOCK);
    if (header.every((byte) => byte === 0)) {
      break;
    }
    const size = octal(header, 124, 12);
    const type = String.fromCharCode(header[156] ?? 0);
    const data = tar.subarray(offset + BLOCK, offset + BLOCK + size);
    offset += BLOCK + Math.ceil(size / BLOCK) * BLOCK;
    if (extend(type, data, extended)) {
      continue;
    }
    const kind =
      KINDS[type] ??
      fail(`Unsupported tar entry type ${JSON.stringify(type)}.`);
    const prefix = field(header, 345, 155);
    const name = field(header, 0, 100);
    const path = checkedPath(
      extended.path ?? (prefix ? `${prefix}/${name}` : name)
    );
    const linkname = extended.linkpath ?? field(header, 157, 100);
    extended = {};
    entries.push({
      path,
      type: kind,
      mode: octal(header, 100, 8) & 0o7777,
      mtime: octal(header, 136, 12),
      linkname: kind === "symlink" ? linkname : "",
      data: kind === "file" ? data.slice() : new Uint8Array(),
    });
  }
  return entries;
}

function put(
  header: Uint8Array,
  offset: number,
  length: number,
  text: string
): void {
  const bytes = encoder.encode(text);
  if (bytes.length > length) {
    fail(`tar field overflow: ${text}`);
  }
  header.set(bytes, offset);
}

function putOctal(
  header: Uint8Array,
  offset: number,
  length: number,
  value: number
): void {
  put(
    header,
    offset,
    length,
    `${value.toString(8).padStart(length - 1, "0")}\0`
  );
}

function splitPath(path: string): { name: string; prefix: string } | undefined {
  if (encoder.encode(path).length <= 100) {
    return { name: path, prefix: "" };
  }
  for (
    let index = path.indexOf("/");
    index !== -1;
    index = path.indexOf("/", index + 1)
  ) {
    const prefix = path.slice(0, index);
    const name = path.slice(index + 1);
    if (
      encoder.encode(prefix).length <= 155 &&
      encoder.encode(name).length <= 100
    ) {
      return { name, prefix };
    }
  }
  return;
}

function header(opts: {
  name: string;
  prefix: string;
  mode: number;
  size: number;
  mtime: number;
  type: string;
  linkname: string;
}): Uint8Array {
  const block = new Uint8Array(BLOCK);
  put(block, 0, 100, opts.name);
  putOctal(block, 100, 8, opts.mode);
  putOctal(block, 108, 8, 0);
  putOctal(block, 116, 8, 0);
  putOctal(block, 124, 12, opts.size);
  putOctal(block, 136, 12, opts.mtime);
  block.fill(0x20, 148, 156);
  put(block, 156, 1, opts.type);
  put(block, 157, 100, opts.linkname);
  put(block, 257, 6, "ustar\0");
  put(block, 263, 2, "00");
  put(block, 265, 32, "root");
  put(block, 297, 32, "root");
  putOctal(block, 329, 8, 0);
  putOctal(block, 337, 8, 0);
  put(block, 345, 155, opts.prefix);
  const sum = block.reduce((total, byte) => total + byte, 0);
  put(block, 148, 8, `${sum.toString(8).padStart(6, "0")}\0 `);
  return block;
}

function paxRecord(key: string, value: string): string {
  const body = ` ${key}=${value}\n`;
  let length = encoder.encode(body).length;
  length += String(length).length;
  if (String(length).length !== String(length - String(length).length).length) {
    length += 1;
  }
  return `${length}${body}`;
}

function padded(data: Uint8Array): Uint8Array[] {
  const rest = data.length % BLOCK;
  return rest === 0 ? [data] : [data, new Uint8Array(BLOCK - rest)];
}

const TYPE_FLAGS: Readonly<Record<TarEntry["type"], string>> = {
  file: "0",
  directory: "5",
  symlink: "2",
};

function fits(text: string, length: number): boolean {
  return encoder.encode(text).length <= length;
}

function entryBlocks(entry: TarEntry, mtime: number): Uint8Array[] {
  const path = entry.type === "directory" ? `${entry.path}/` : entry.path;
  const split = splitPath(path);
  const longLink = !fits(entry.linkname, 100);
  const records = `${split ? "" : paxRecord("path", path)}${longLink ? paxRecord("linkpath", entry.linkname) : ""}`;
  const blocks: Uint8Array[] = [];
  if (records) {
    const data = encoder.encode(records);
    blocks.push(
      header({
        name: "././@PaxHeader",
        prefix: "",
        mode: 0o644,
        size: data.length,
        mtime,
        type: "x",
        linkname: "",
      }),
      ...padded(data)
    );
  }
  const names = split ?? { name: path.slice(-100), prefix: "" };
  const data = entry.type === "file" ? entry.data : new Uint8Array();
  blocks.push(
    header({
      ...names,
      mode: entry.mode,
      size: data.length,
      mtime,
      type: TYPE_FLAGS[entry.type],
      linkname: longLink ? "" : entry.linkname,
    })
  );
  if (data.length > 0) {
    blocks.push(...padded(data));
  }
  return blocks;
}

/**
 * Serialize `entries` deterministically: sorted by path bytes, POSIX ustar headers (a pax
 * `path`/`linkpath` record only when a name does not fit), owner root:root (0:0), `mtime`
 * for every entry and no other metadata.
 */
export function writeTar(
  entries: readonly TarEntry[],
  mtime: number
): Uint8Array {
  const sorted = [...entries].sort((a, b) =>
    Buffer.compare(Buffer.from(a.path), Buffer.from(b.path))
  );
  return Buffer.concat([
    ...sorted.flatMap((entry) => entryBlocks(entry, mtime)),
    new Uint8Array(BLOCK * 2),
  ]);
}

/** gzip with no file name and a zero timestamp, the equivalent of `gzip -n -9`. */
export function deterministicGzip(data: Uint8Array): Uint8Array {
  const gz = Bun.gzipSync(new Uint8Array(data), { level: 9 });
  if (
    gz[0] !== 0x1f ||
    gz[1] !== 0x8b ||
    gz[3] !== 0 ||
    gz.subarray(4, 8).some(Boolean)
  ) {
    fail("gzip header carries a name, flags or a timestamp.");
  }
  return gz;
}

/** Decompress a gzip stream. */
export function gunzip(data: Uint8Array): Uint8Array {
  return Bun.gunzipSync(new Uint8Array(data));
}

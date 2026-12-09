import { afterEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  rm,
  stat,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { exportCaddyCaFromContainer } from "../src/lib/caddy-ca-export.ts";
import { ensurePublicTrustFileReadable } from "../src/lib/public-trust-file-mode.ts";
import { CURRENT_CA_PEM, OLD_CA_PEM } from "./helpers/ca-certificates.ts";

// Not a key: the marker alone is what the content check looks for.
const KEY_MARKER = [
  "-----BEGIN PRIVATE KEY-----",
  "AAAA",
  "-----END PRIVATE KEY-----",
  "",
].join("\n");

const directories: string[] = [];
afterEach(async () => {
  for (const directory of directories.splice(0)) {
    await rm(directory, { recursive: true, force: true });
  }
});

async function fixture(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "hack-trust-mode-"));
  directories.push(directory);
  return directory;
}

async function fileWithMode(opts: {
  readonly directory: string;
  readonly name: string;
  readonly text: string;
  readonly mode: number;
}): Promise<string> {
  const path = join(opts.directory, opts.name);
  await writeFile(path, opts.text);
  // chmod, not a create mode: the result must not depend on the umask.
  await chmod(path, opts.mode);
  return path;
}

const modeOf = async (path: string): Promise<number> =>
  (await stat(path)).mode & 0o777;

describe("public trust file mode", () => {
  test("an owner-only certificate file becomes 0644", async () => {
    const directory = await fixture();
    const path = await fileWithMode({
      directory,
      name: "root.crt",
      text: CURRENT_CA_PEM,
      mode: 0o600,
    });
    expect(await ensurePublicTrustFileReadable(path)).toBe("widened");
    expect(await modeOf(path)).toBe(0o644);
    expect(await Bun.file(path).text()).toBe(CURRENT_CA_PEM);
  });

  test("a bundle with comments between certificates is still only certificates", async () => {
    const directory = await fixture();
    const path = await fileWithMode({
      directory,
      name: "bundle.pem",
      text: `# Public root\n${OLD_CA_PEM}\n# Local CA\n${CURRENT_CA_PEM}`,
      mode: 0o600,
    });
    expect(await ensurePublicTrustFileReadable(path)).toBe("widened");
    expect(await modeOf(path)).toBe(0o644);
  });

  test("a file others can already read keeps its mode", async () => {
    const directory = await fixture();
    for (const mode of [0o644, 0o664, 0o444]) {
      const path = await fileWithMode({
        directory,
        name: `readable-${mode.toString(8)}.crt`,
        text: CURRENT_CA_PEM,
        mode,
      });
      expect(await ensurePublicTrustFileReadable(path)).toBe("readable");
      expect(await modeOf(path)).toBe(mode);
    }
  });

  test("a file that holds a private key, or no certificate, is never widened", async () => {
    const directory = await fixture();
    for (const [name, text] of [
      ["with-key.pem", `${CURRENT_CA_PEM}\n${KEY_MARKER}`],
      ["key-only.pem", KEY_MARKER],
      ["notes.txt", "not a certificate\n"],
      ["empty.crt", ""],
    ] as const) {
      const path = await fileWithMode({ directory, name, text, mode: 0o600 });
      expect(await ensurePublicTrustFileReadable(path)).toBe("left");
      expect(await modeOf(path)).toBe(0o600);
    }
  });

  test("a link, a directory and a missing path are left alone", async () => {
    const directory = await fixture();
    const target = await fileWithMode({
      directory,
      name: "target.crt",
      text: CURRENT_CA_PEM,
      mode: 0o600,
    });
    const link = join(directory, "link.crt");
    await symlink(target, link);
    expect(await ensurePublicTrustFileReadable(link)).toBe("left");
    expect(await modeOf(target)).toBe(0o600);

    const folder = join(directory, "folder");
    await mkdir(folder, { mode: 0o700 });
    expect(await ensurePublicTrustFileReadable(folder)).toBe("left");
    expect(await modeOf(folder)).toBe(0o700);

    expect(
      await ensurePublicTrustFileReadable(join(directory, "missing.crt"))
    ).toBe("left");
  });
});

describe("local CA export from the Caddy container", () => {
  /** `docker cp` replaces the file and keeps the container's mode: 0600. */
  const dockerCpLike =
    (pem: string, calls: string[][] = []) =>
    async (argv: readonly string[]): Promise<number> => {
      calls.push([...argv]);
      const destination = argv.at(-1) ?? "";
      await rm(destination, { force: true });
      await writeFile(destination, pem);
      await chmod(destination, 0o600);
      return 0;
    };

  test("the export is 0644 although docker cp wrote it 0600", async () => {
    const directory = await fixture();
    const certPath = join(directory, "caddy-local-authority.crt");
    const calls: string[][] = [];
    const exitCode = await exportCaddyCaFromContainer({
      containerId: "abc123",
      certPath,
      copy: dockerCpLike(CURRENT_CA_PEM, calls),
    });
    expect(exitCode).toBe(0);
    expect(calls).toEqual([
      [
        "docker",
        "cp",
        "abc123:/data/caddy/pki/authorities/local/root.crt",
        certPath,
      ],
    ]);
    expect(await modeOf(certPath)).toBe(0o644);
    expect(await Bun.file(certPath).text()).toBe(CURRENT_CA_PEM);
  });

  test("an export an earlier Hack left 0600 is repaired by the next export", async () => {
    const directory = await fixture();
    const certPath = await fileWithMode({
      directory,
      name: "caddy-local-authority.crt",
      text: OLD_CA_PEM,
      mode: 0o600,
    });
    await exportCaddyCaFromContainer({
      containerId: "abc123",
      certPath,
      copy: dockerCpLike(CURRENT_CA_PEM),
    });
    expect(await modeOf(certPath)).toBe(0o644);
    expect(await Bun.file(certPath).text()).toBe(CURRENT_CA_PEM);
  });

  test("a failed copy changes nothing", async () => {
    const directory = await fixture();
    const certPath = await fileWithMode({
      directory,
      name: "caddy-local-authority.crt",
      text: OLD_CA_PEM,
      mode: 0o600,
    });
    const exitCode = await exportCaddyCaFromContainer({
      containerId: "abc123",
      certPath,
      copy: async () => 1,
    });
    expect(exitCode).toBe(1);
    expect(await modeOf(certPath)).toBe(0o600);
    expect(await Bun.file(certPath).text()).toBe(OLD_CA_PEM);
  });
});

import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const version = "5.0.0-next.17";
const revision = "a".repeat(40);
const indexType = "application/vnd.oci.image.index.v1+json";
const manifestType = "application/vnd.oci.image.manifest.v1+json";

// Small standalone OCI exports model the read-only, shared blobs written by
// BuildKit. Skopeo can inspect and copy them without a daemon or a registry.
function fixture(directory: string, arch: string, wrongSubject = false) {
  const blobs = join(directory, "blobs", "sha256");
  mkdirSync(blobs, { recursive: true });
  function blob(mediaType: string, value: unknown) {
    const data = Buffer.from(JSON.stringify(value));
    const hash = new Bun.CryptoHasher("sha256").update(data).digest("hex");
    writeFileSync(join(blobs, hash), data, { mode: 0o444 });
    return { mediaType, digest: `sha256:${hash}`, size: data.length };
  }
  const config = blob("application/vnd.oci.image.config.v1+json", {
    architecture: arch,
    os: "linux",
    rootfs: { type: "layers", diff_ids: [] },
    config: {
      Labels: {
        "org.opencontainers.image.title": "hack",
        "org.opencontainers.image.version": version,
        "org.opencontainers.image.revision": revision,
      },
    },
  });
  const image = blob(manifestType, {
    schemaVersion: 2,
    mediaType: manifestType,
    config,
    layers: [],
  });
  const proof = blob(manifestType, {
    schemaVersion: 2,
    mediaType: manifestType,
    subject: image,
    artifactType: "application/vnd.docker.attestation.manifest.v1+json",
    config: blob("application/vnd.oci.empty.v1+json", {}),
    layers: [blob("application/vnd.in-toto+json", { subject: [image] })],
  });
  const manifests = [
    { ...image, platform: { architecture: arch, os: "linux" } },
    {
      ...proof,
      platform: { architecture: "unknown", os: "unknown" },
      annotations: {
        "vnd.docker.reference.type": "attestation-manifest",
        "vnd.docker.reference.digest": wrongSubject
          ? proof.digest
          : image.digest,
      },
    },
  ];
  const index = blob(indexType, {
    schemaVersion: 2,
    mediaType: indexType,
    manifests,
  });
  writeFileSync(
    join(directory, "oci-layout"),
    JSON.stringify({ imageLayoutVersion: "1.0.0" })
  );
  writeFileSync(
    join(directory, "index.json"),
    JSON.stringify({
      schemaVersion: 2,
      mediaType: indexType,
      manifests: [index],
    })
  );
  return manifests;
}

test.skipIf(
  process.platform !== "linux" || !Bun.which("skopeo") || !Bun.which("jq")
)(
  "OCI assembly preserves both native manifests and proofs, and rejects mixed inputs",
  () => {
    const root = mkdtempSync(join(tmpdir(), "hack-oci-"));
    try {
      const amd64 = fixture(join(root, "amd64"), "amd64");
      const arm64 = fixture(join(root, "arm64"), "arm64");
      fixture(join(root, "mismatched"), "arm64", true);
      const assemble = (arch: string, variant = "runtime") =>
        spawnSyncBounded(
          [
            "bash",
            join(import.meta.dir, "../scripts/runtime-image-oci.sh"),
            "assemble",
            variant,
            version,
            revision,
            "amd64",
            arch,
            `pair-${arch}-${variant}`,
          ],
          { cwd: root, timeout: 10_000 }
        );
      const result = assemble("arm64");
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      const copy = spawnSyncBounded(
        ["skopeo", "inspect", "--raw", "oci:pair-arm64-runtime-readback"],
        { cwd: root, timeout: 5000 }
      );
      expect(copy.exitCode, copy.stderr.toString()).toBe(0);
      expect(JSON.parse(copy.stdout.toString()).manifests).toEqual([
        ...amd64,
        ...arm64,
      ]);
      expect(assemble("amd64").exitCode).not.toBe(0);
      expect(assemble("mismatched").exitCode).not.toBe(0);
      expect(assemble("arm64", "slim").exitCode).not.toBe(0);
    } finally {
      rmSync(root, { force: true, recursive: true });
    }
  },
  30_000
);

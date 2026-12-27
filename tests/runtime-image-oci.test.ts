import { expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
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
      // A fresh dispatch must reproduce the same index bytes, including
      // provenance, from a new copy of the two original layouts.
      cpSync(join(root, "arm64"), join(root, "recovered"), { recursive: true });
      const retry = assemble("recovered");
      expect(retry.exitCode, retry.stderr.toString()).toBe(0);
      expect(retry.stdout.toString()).toEqual(result.stdout.toString());
      expect(assemble("amd64").exitCode).not.toBe(0);
      expect(assemble("mismatched").exitCode).not.toBe(0);
      expect(assemble("arm64", "slim").exitCode).not.toBe(0);
    } finally {
      rmSync(root, { force: true, recursive: true });
    }
  },
  30_000
);

// Use real Skopeo conversion, but leave Docker and the image's own tests to
// the native runners. A build or load before label verification must fail.
test.skipIf(
  process.platform !== "linux" || !Bun.which("skopeo") || !Bun.which("jq")
)(
  "recovery smoke checks source labels and loads the original archive without building",
  () => {
    const root = mkdtempSync(join(tmpdir(), "hack-smoke-"));
    try {
      const arch = process.arch === "arm64" ? "arm64" : "amd64";
      fixture(join(root, "runtime"), arch);
      const run = (
        expectedVersion: string,
        expectedSha: string,
        expectedArch: string
      ) =>
        spawnSyncBounded(
          [
            "bash",
            "-c",
            `
          set -euo pipefail
          export RUNNER_TEMP=$PWD
          git() { [[ "$*" == "rev-parse HEAD" ]] && echo "${revision}"; }
          docker() {
            echo invoked
            [[ "$1" == load && "$2" == --input && -s "$3" ]]
          }
          bun() { [[ "$1" == scripts/runtime-image-smoke.ts ]] && echo smoked; }
          source "$0" "$@"
        `,
            join(import.meta.dir, "../scripts/runtime-image-oci.sh"),
            "smoke",
            "runtime",
            expectedVersion,
            expectedSha,
            `linux/${expectedArch}`,
            "runtime",
            "hack-image:verified",
          ],
          { cwd: root, timeout: 10_000 }
        );
      for (const result of [
        run("5.0.0-next.18", revision, arch),
        run(version, "b".repeat(40), arch),
        run(version, revision, arch === "amd64" ? "arm64" : "amd64"),
      ]) {
        expect(result.exitCode).not.toBe(0);
        expect(result.stdout.toString()).not.toContain("invoked");
      }
      const ok = run(version, revision, arch);
      expect(ok.exitCode, ok.stderr.toString()).toBe(0);
      expect(ok.stdout.toString()).toContain("invoked\nsmoked");
    } finally {
      rmSync(root, { force: true, recursive: true });
    }
  },
  45_000
);

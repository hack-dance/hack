import { expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const version = "5.0.0-next.17";
const revision = "a".repeat(40);
const indexType = "application/vnd.oci.image.index.v1+json";
const manifestType = "application/vnd.oci.image.manifest.v1+json";

// Stop at Buildx so the test can inspect the actual export without a daemon.
test("native OCI exports name each variant for BuildKit provenance", () => {
  const root = mkdtempSync(join(tmpdir(), "hack-export-"));
  try {
    for (const variant of ["runtime", "slim"]) {
      const tag = `ghcr.io/example/hack:${version}${variant === "slim" ? "-slim" : ""}`;
      const result = spawnSyncBounded(
        [
          "bash",
          "-c",
          `
          set -euo pipefail
          export RUNTIME_TAG="ghcr.io/example/hack:${version}"
          export SLIM_TAG="$RUNTIME_TAG-slim"
          git() { [[ "$*" == "rev-parse HEAD" ]] && echo "${revision}"; }
          docker() { printf '%s\\n' "$@"; exit 0; }
          source "$0" "$@"
        `,
          join(import.meta.dir, "../scripts/runtime-image-oci.sh"),
          "build",
          variant,
          version,
          revision,
          "linux/amd64",
          "layout",
          "local-smoke:only",
        ],
        { cwd: root, timeout: 5000 }
      );
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      const args = result.stdout.toString().trim().split("\n");
      expect(args.slice(0, 2)).toEqual(["buildx", "build"]);
      expect(args.filter((arg) => arg === "--tag")).toHaveLength(1);
      expect(args[args.indexOf("--tag") + 1]).toBe(tag);
      expect(args).toContain("--provenance=mode=min");
      expect(args).toContain("type=oci,tar=false,dest=layout");
      expect(args).not.toContain("--push");
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

// Small standalone OCI exports model the read-only, shared blobs written by
// BuildKit. Skopeo can inspect and copy them without a daemon or a registry.
function fixture(
  directory: string,
  arch: string,
  issue?: "reference" | "empty" | "wrong-digest"
) {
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
  const predicateType = "https://slsa.dev/provenance/v1";
  const subject = {
    name: `pkg:docker/ghcr.io/example/hack@${version}?platform=linux%2F${arch}`,
    digest: {
      sha256: (issue === "wrong-digest" ? config : image).digest.slice(7),
    },
  };
  const proof = blob(manifestType, {
    schemaVersion: 2,
    mediaType: manifestType,
    subject: image,
    artifactType: "application/vnd.docker.attestation.manifest.v1+json",
    config: blob("application/vnd.oci.empty.v1+json", {}),
    layers: [
      {
        ...blob("application/vnd.in-toto+json", {
          predicateType,
          subject: issue === "empty" ? [] : [subject],
        }),
        annotations: { "in-toto.io/predicate-type": predicateType },
      },
    ],
  });
  const manifests = [
    { ...image, platform: { architecture: arch, os: "linux" } },
    {
      ...proof,
      platform: { architecture: "unknown", os: "unknown" },
      annotations: {
        "vnd.docker.reference.type": "attestation-manifest",
        "vnd.docker.reference.digest":
          issue === "reference" ? proof.digest : image.digest,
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
      fixture(join(root, "mismatched"), "arm64", "reference");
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
      const warning =
        "Could not confirm the provenance subject for runtime linux/";
      expect(result.stderr.toString()).not.toContain(warning);
      for (const issue of ["empty", "wrong-digest"] as const) {
        fixture(join(root, issue), "arm64", issue);
        const legacy = assemble(issue);
        expect(legacy.exitCode, legacy.stderr.toString()).toBe(0);
        expect(legacy.stderr.toString()).toContain(`${warning}arm64`);
        expect(legacy.stderr.toString()).not.toContain(`${warning}amd64`);
      }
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

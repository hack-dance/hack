import { describe, expect, test } from "bun:test";
import path from "node:path";
import {
  parseArgs,
  RUNTIME_IMAGE_VARIANTS,
} from "../scripts/build-node-runtime-image.ts";
import { resolveRuntimeImageTags } from "../scripts/resolve-runtime-image-tags.ts";
import {
  validateDoctorJsonResult,
  validateVersionOutput,
} from "../scripts/runtime-image-smoke.ts";

const repoRoot = path.resolve(import.meta.dir, "..");

describe("build-node-runtime-image CLI", () => {
  test("defaults to the v5 runtime variant and keeps slim and legacy node-runtime", () => {
    expect(RUNTIME_IMAGE_VARIANTS.runtime.dockerfile).toBe(
      "docker/runtime/Dockerfile"
    );
    expect(RUNTIME_IMAGE_VARIANTS.slim.dockerfile).toBe(
      "docker/slim-runtime/Dockerfile"
    );
    expect(RUNTIME_IMAGE_VARIANTS["node-runtime"].dockerfile).toBe(
      "docker/node-runtime/Dockerfile"
    );

    const parsed = parseArgs({ argv: [] });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) {
      return;
    }
    expect(parsed.args.variant).toBe("runtime");
    expect(parsed.args.version).toBeNull();
    expect(parsed.args.tags).toEqual(["hack-runtime:dev"]);
  });

  test("accepts --version and explicit variants", () => {
    const parsed = parseArgs({
      argv: [
        "--variant",
        "slim",
        "--version",
        "v5.0.0-next.36",
        "--platform",
        "linux/amd64,linux/arm64",
        "--push",
        "--tag",
        "ghcr.io/hack-dance/hack:next-slim",
      ],
    });
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) {
      return;
    }
    expect(parsed.args.variant).toBe("slim");
    expect(parsed.args.version).toBe("5.0.0-next.36");
    expect(parsed.args.push).toBe(true);
    expect(parsed.args.tags).toEqual(["ghcr.io/hack-dance/hack:next-slim"]);
  });

  test("rejects invalid variants and invalid versions", () => {
    const badVariant = parseArgs({ argv: ["--variant", "unknown"] });
    expect(badVariant.ok).toBe(false);

    const badVersion = parseArgs({ argv: ["--version", "not-a-semver"] });
    expect(badVersion.ok).toBe(false);
  });
});

describe("resolve-runtime-image-tags", () => {
  test("resolves prerelease tags for GHCR and Docker Hub without touching latest or slim", () => {
    const resolved = resolveRuntimeImageTags({
      channel: "prerelease",
      version: "v5.0.0-next.36",
      ghcrOwner: "hack-dance",
    });

    expect(resolved.version).toBe("5.0.0-next.36");
    expect(resolved.runtimeTags).toEqual([
      "docker.io/hackdance/hack:5.0.0-next.36",
      "docker.io/hackdance/hack:next",
      "ghcr.io/hack-dance/hack:5.0.0-next.36",
      "ghcr.io/hack-dance/hack:next",
    ]);
    expect(resolved.slimTags).toEqual([
      "docker.io/hackdance/hack:5.0.0-next.36-slim",
      "docker.io/hackdance/hack:next-slim",
      "ghcr.io/hack-dance/hack:5.0.0-next.36-slim",
      "ghcr.io/hack-dance/hack:next-slim",
    ]);
    for (const tag of [...resolved.runtimeTags, ...resolved.slimTags]) {
      expect(tag.endsWith(":latest")).toBe(false);
      expect(tag.endsWith(":slim")).toBe(false);
    }
  });

  test("resolves stable tags with latest and slim", () => {
    const resolved = resolveRuntimeImageTags({
      channel: "stable",
      version: "5.0.0",
      ghcrOwner: "hack-dance",
      includeDockerhub: false,
    });

    expect(resolved.dockerhubImage).toBeNull();
    expect(resolved.runtimeTags).toEqual([
      "ghcr.io/hack-dance/hack:5.0.0",
      "ghcr.io/hack-dance/hack:latest",
    ]);
    expect(resolved.slimTags).toEqual([
      "ghcr.io/hack-dance/hack:5.0.0-slim",
      "ghcr.io/hack-dance/hack:slim",
    ]);
  });

  test("refuses channel/version mismatches", () => {
    expect(() =>
      resolveRuntimeImageTags({
        channel: "prerelease",
        version: "5.0.0",
        ghcrOwner: "hack-dance",
      })
    ).toThrow("Invalid prerelease image version");

    expect(() =>
      resolveRuntimeImageTags({
        channel: "stable",
        version: "5.0.0-next.36",
        ghcrOwner: "hack-dance",
      })
    ).toThrow("Invalid stable image version");
  });
});

describe("runtime-image-smoke validators", () => {
  test("validates hack --version output", () => {
    expect(
      validateVersionOutput({
        stdout: "hack v5.0.0-next.36\n",
        expectedVersion: "5.0.0-next.36",
      })
    ).toBe("hack v5.0.0-next.36");

    expect(
      validateVersionOutput({
        stdout: "hack v5.0.0\n",
        expectedVersion: null,
      })
    ).toBe("hack v5.0.0");

    expect(() =>
      validateVersionOutput({
        stdout: "hack v5.0.0-next.35\n",
        expectedVersion: "5.0.0-next.36",
      })
    ).toThrow("expected");
  });

  test("validates hack doctor --json envelope and exit code parity", () => {
    const runtimePayload = JSON.stringify({
      ok: true,
      data: {
        engine: "compose",
        schema: 2,
        checks: [
          { id: "docker", status: "ok", detail: "Docker 27.5.1" },
          {
            id: "docker compose",
            status: "ok",
            detail: "Docker Compose version v2.33.0",
          },
          { id: "caddy", status: "error", detail: "Daemon unreachable" },
        ],
        summary: ["1 errors"],
        counts: { ok: 2, warn: 0, error: 1 },
      },
    });

    const parsed = validateDoctorJsonResult({
      stdout: runtimePayload,
      exitCode: 1,
      variant: "runtime",
    });
    expect(parsed.data.counts.error).toBe(1);

    expect(() =>
      validateDoctorJsonResult({
        stdout: runtimePayload,
        exitCode: 0,
        variant: "runtime",
      })
    ).toThrow("exited 0");

    const missingDocker = JSON.stringify({
      ok: true,
      data: {
        engine: "compose",
        schema: 2,
        checks: [{ id: "bun", status: "ok", detail: "1.4.4" }],
        summary: ["ok"],
        counts: { ok: 1, warn: 0, error: 0 },
      },
    });
    expect(
      validateDoctorJsonResult({
        stdout: missingDocker,
        exitCode: 0,
        variant: "slim",
      }).data.counts.ok
    ).toBe(1);
    expect(() =>
      validateDoctorJsonResult({
        stdout: missingDocker,
        exitCode: 0,
        variant: "runtime",
      })
    ).toThrow('doctor check "docker" must be ok');
  });
});

describe("Dockerfiles and image/feature workflows", () => {
  test("docker/runtime/Dockerfile stays plain with no surprising entrypoint and legacy node-runtime remains intact", async () => {
    const runtimeDockerfile = await Bun.file(
      path.join(repoRoot, "docker/runtime/Dockerfile")
    ).text();
    expect(runtimeDockerfile).not.toMatch(/^\s*ENTRYPOINT\b/m);
    expect(runtimeDockerfile).not.toMatch(/^\s*ENV\s+HOME=/m);
    expect(runtimeDockerfile).toContain("FROM docker:27-cli AS docker-cli");
    expect(runtimeDockerfile).toContain("hack-lifecycle-supervisor");
    expect(runtimeDockerfile).toContain("hack-config-compiler");
    expect(runtimeDockerfile).toContain("ARG HACK_VERSION");
    for (const variant of ["runtime", "slim-runtime", "node-runtime"]) {
      const recipe = await Bun.file(
        path.join(repoRoot, "docker", variant, "Dockerfile")
      ).text();
      const native = recipe.split(" AS cli-build\n")[1]?.split("\nFROM ")[0];
      expect(native).toContain("packages/hack-cli/Cargo.toml");
      expect(native).toContain("bash scripts/setup-cli-zig.sh /opt/zig");
      expect(native).toContain('ENV PATH="/opt/zig:$PATH"');
      expect(native).toContain("COPY src/project-private-files.json ./src/");
      // Cargo embeds these non-crate inputs, including the published agent guides.
      for (const input of [
        "src/ui/planet-animations.data.ts",
        "src/lib/service-catalog.json",
        "src/lib/dependency-cache.sh.in",
        ".codex/skills/hack-cli/SKILL.md",
        ".codex/skills/hack-init/SKILL.md",
        ".cursor/rules/hack.mdc",
      ]) {
        expect(native).toContain(input);
      }
      expect(native).not.toContain("bun");
      expect(native).not.toContain("node_modules");
      expect(recipe).toContain(
        "COPY --from=hack-build /out/hack /usr/local/bin/hack-cli-compat"
      );
      expect(recipe).toContain(
        "COPY --from=cli-build /build/cli/release/hack /usr/local/bin/hack"
      );
    }

    const legacyDockerfile = Bun.file(
      path.join(repoRoot, "docker/node-runtime/Dockerfile")
    );
    expect(await legacyDockerfile.exists()).toBe(true);
  });

  test("publish workflows have safe defaults, no inline ${{ in run steps, native amd64+arm64 smoke gate, pinned CLI, and isolated Feature namespace", async () => {
    const publishImagesRaw = await Bun.file(
      path.join(repoRoot, ".github/workflows/publish-runtime-images.yml")
    ).text();
    const publishImages = Bun.YAML.parse(publishImagesRaw) as {
      on: {
        workflow_dispatch: { inputs: { push?: { default?: unknown } } };
      };
      jobs: Record<
        string,
        {
          needs?: string | string[];
          strategy?: {
            matrix?: {
              include?: Array<{ os?: string; platform?: string }>;
            };
          };
          steps?: Array<{ run?: string }>;
        }
      >;
    };
    expect(publishImages.on.workflow_dispatch.inputs.push?.default).toBe(false);
    expect(publishImages.jobs.verify?.strategy?.matrix?.include).toEqual([
      { os: "ubuntu-24.04", platform: "linux/amd64" },
      { os: "ubuntu-24.04-arm", platform: "linux/arm64" },
    ]);
    expect(publishImages.jobs.publish?.needs).toBe("verify");

    const publishFeatureRaw = await Bun.file(
      path.join(repoRoot, ".github/workflows/publish-devcontainer-feature.yml")
    ).text();
    const publishFeature = Bun.YAML.parse(publishFeatureRaw) as {
      on: {
        workflow_dispatch: { inputs: { push?: { default?: unknown } } };
      };
      jobs: Record<
        string,
        {
          steps?: Array<{ run?: string }>;
        }
      >;
    };
    expect(publishFeature.on.workflow_dispatch.inputs.push?.default).toBe(
      false
    );
    // 3-segment namespace prevents devcontainer-collection.json from overwriting
    // the container image tag `ghcr.io/<owner>/hack:latest`.
    expect(publishFeatureRaw).toContain('--namespace "${owner}/hack/features"');
    expect(publishFeatureRaw).not.toMatch(/@devcontainers\/cli\s/);
    expect(publishFeatureRaw).toMatch(/@devcontainers\/cli@\d+\.\d+\.\d+/);

    const ciWorkflowRaw = await Bun.file(
      path.join(repoRoot, ".github/workflows/ci.yml")
    ).text();
    expect(ciWorkflowRaw).not.toMatch(/@devcontainers\/cli\s/);
    expect(ciWorkflowRaw).toMatch(/@devcontainers\/cli@\d+\.\d+\.\d+/);

    for (const workflow of [publishImages, publishFeature]) {
      for (const job of Object.values(workflow.jobs)) {
        for (const step of job.steps ?? []) {
          expect(step.run ?? "").not.toContain("${{");
        }
      }
    }

    const prerelease = Bun.YAML.parse(
      await Bun.file(
        path.join(repoRoot, ".github/workflows/prerelease.yml")
      ).text()
    ) as {
      jobs: Record<
        string,
        {
          if?: string;
          needs?: string[];
          uses?: string;
          with?: Record<string, unknown>;
        }
      >;
    };
    expect(prerelease.jobs["publish-images"]?.uses).toBe(
      "./.github/workflows/publish-runtime-images.yml"
    );
    expect(prerelease.jobs["publish-images"]?.needs).toEqual([
      "plan",
      "publish",
    ]);
    expect(prerelease.jobs["publish-images"]?.if).toContain("inputs.publish");
    expect(prerelease.jobs["publish-images"]?.with?.channel).toBe("prerelease");

    expect(prerelease.jobs["publish-devcontainer-feature"]?.uses).toBe(
      "./.github/workflows/publish-devcontainer-feature.yml"
    );
    expect(prerelease.jobs["publish-devcontainer-feature"]?.needs).toEqual([
      "plan",
      "publish",
    ]);

    const release = Bun.YAML.parse(
      await Bun.file(
        path.join(repoRoot, ".github/workflows/release.yml")
      ).text()
    ) as {
      jobs: Record<
        string,
        {
          if?: string;
          needs?: string[];
          uses?: string;
          with?: Record<string, unknown>;
        }
      >;
    };
    expect(release.jobs["publish-images"]?.uses).toBe(
      "./.github/workflows/publish-runtime-images.yml"
    );
    expect(release.jobs["publish-images"]?.needs).toEqual([
      "plan-stable",
      "create-release",
    ]);
    expect(release.jobs["publish-images"]?.with?.channel).toBe("stable");
    expect(release.jobs["publish-devcontainer-feature"]?.uses).toBe(
      "./.github/workflows/publish-devcontainer-feature.yml"
    );

    const legacyWorkflow = Bun.YAML.parse(
      await Bun.file(
        path.join(repoRoot, ".github/workflows/release-node-runtime-image.yml")
      ).text()
    ) as {
      on: Record<string, unknown>;
    };
    expect(legacyWorkflow.on.push).toBeUndefined();
    expect(legacyWorkflow.on.workflow_dispatch).toBeDefined();
  });
});

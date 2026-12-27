import { join } from "node:path";
import { isRecord } from "../src/lib/guards.ts";
import {
  checkPublishedImageSource,
  requirePreviewDispatch,
} from "./check-published-image.ts";
import { githubApi } from "./prerelease-plan.ts";
import { resolveRuntimeImageTags } from "./resolve-runtime-image-tags.ts";

type Target = {
  readonly layout: string;
  readonly digest: string;
  readonly versioned: string;
  readonly alias: string;
};

type Registry = {
  readonly list: (repository: string) => Promise<readonly string[]>;
  readonly inspect: (tag: string) => Promise<string>;
  readonly copy: (layout: string, tag: string) => Promise<void>;
};

async function verify(registry: Registry, tag: string, digest: string) {
  if ((await registry.inspect(tag)) !== digest) {
    throw new Error(`Unexpected index digest for ${tag}`);
  }
}

// Preflight both variants and all destinations before making any changes.
// A failed read cannot establish that a versioned tag is free.
async function existingVersions(
  targets: readonly Target[],
  registry: Registry
) {
  const tags = new Map<string, readonly string[]>();
  const existing = new Set<string>();
  for (const { versioned, digest } of targets) {
    const separator = versioned.lastIndexOf(":");
    const repo = versioned.slice(0, separator);
    const versions = tags.get(repo) ?? (await registry.list(repo));
    tags.set(repo, versions);
    if (versions.includes(versioned.slice(separator + 1))) {
      await verify(registry, versioned, digest);
      existing.add(versioned);
    }
  }
  return existing;
}

/** The workflow serializes writers for a channel. Only promote a complete set. */
export async function publishRuntimeIndexes(options: {
  readonly targets: readonly Target[];
  readonly registry: Registry;
  readonly checkCurrent: () => Promise<void>;
}) {
  const { targets, registry, checkCurrent } = options;
  await checkCurrent();
  const existing = await existingVersions(targets, registry);
  for (const { layout, digest, versioned } of targets) {
    if (!existing.has(versioned)) {
      await registry.copy(layout, versioned);
      await verify(registry, versioned, digest);
    }
  }
  // The CLI may have published another preview while the layers uploaded.
  await checkCurrent();
  for (const { layout, digest, alias } of targets) {
    await registry.copy(layout, alias);
    await verify(registry, alias, digest);
  }
}

async function indexDigest(layout: string): Promise<string> {
  const index: unknown = await Bun.file(join(layout, "index.json")).json();
  const [manifest] =
    isRecord(index) &&
    Array.isArray(index.manifests) &&
    index.manifests.length === 1
      ? index.manifests
      : [];
  if (
    !isRecord(manifest) ||
    typeof manifest.digest !== "string" ||
    !/^sha256:[a-f0-9]{64}$/.test(manifest.digest)
  ) {
    throw new Error("Expected one verified OCI index");
  }
  return manifest.digest;
}

async function skopeo(operation: string, ...args: string[]) {
  const auth = join(
    process.env.DOCKER_CONFIG || join(process.env.HOME ?? "", ".docker"),
    "config.json"
  );
  const result = Bun.spawn(["skopeo", operation, "--authfile", auth, ...args], {
    stdout: "pipe",
    stderr: "inherit",
    stdin: "ignore",
  });
  const [exitCode, output] = await Promise.all([
    result.exited,
    new Response(result.stdout).arrayBuffer(),
  ]);
  if (exitCode !== 0) {
    throw new Error(`Skopeo ${operation} failed`);
  }
  return Buffer.from(output);
}

const registry: Registry = {
  async list(repo) {
    const data: unknown = JSON.parse(
      (await skopeo("list-tags", `docker://${repo}`)).toString()
    );
    if (
      !(
        isRecord(data) &&
        Array.isArray(data.Tags) &&
        data.Tags.every((name) => typeof name === "string")
      )
    ) {
      throw new Error(`Cannot read tags for ${repo}`);
    }
    return data.Tags;
  },
  async inspect(tag) {
    const bytes = await skopeo("inspect", "--raw", `docker://${tag}`);
    return `sha256:${new Bun.CryptoHasher("sha256").update(bytes).digest("hex")}`;
  },
  async copy(layout, tag) {
    await skopeo(
      "copy",
      "--all",
      "--preserve-digests",
      `oci:${layout}`,
      `docker://${tag}`
    );
  },
};

if (import.meta.main) {
  const env = process.env;
  const channel = env.IMAGE_CHANNEL;
  if (
    env.GITHUB_ACTIONS !== "true" ||
    env.GITHUB_REPOSITORY !== "hack-dance/hack" ||
    !env.RUNNER_TEMP ||
    !(channel === "stable" || channel === "prerelease")
  ) {
    throw new Error("Expected a runtime image workflow");
  }
  const tags = resolveRuntimeImageTags({
    channel,
    version: env.IMAGE_VERSION ?? "",
    ghcrOwner: env.GITHUB_REPOSITORY_OWNER ?? "",
    includeDockerhub: env.HAS_DOCKERHUB === "true",
  });
  const targets: Target[] = [];
  for (const variant of ["runtime", "slim"] as const) {
    const layout = join(env.RUNNER_TEMP, "images", variant);
    const digest = await indexDigest(layout);
    const pairs = variant === "runtime" ? tags.runtimeTags : tags.slimTags;
    for (let i = 0; i < pairs.length; i += 2) {
      const versioned = pairs[i];
      const alias = pairs[i + 1];
      if (!(versioned && alias)) {
        throw new Error("Incomplete image tag set");
      }
      targets.push({ layout, digest, versioned, alias });
    }
  }
  await publishRuntimeIndexes({
    registry,
    targets,
    async checkCurrent() {
      if (channel === "prerelease") {
        requirePreviewDispatch(env, true);
        await checkPublishedImageSource({
          api: githubApi(),
          version: tags.version,
          revision: env.IMAGE_REVISION ?? "",
          publish: false,
        });
      }
    },
  });
  for (const item of targets) {
    console.log(
      `${item.versioned} and ${item.alias} verified at ${item.digest}`
    );
  }
}

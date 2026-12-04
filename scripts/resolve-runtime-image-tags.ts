#!/usr/bin/env bun

import { appendFile } from "node:fs/promises";

export type RuntimeImageChannel = "prerelease" | "stable";

export type ResolveRuntimeImageTagsInput = {
  readonly channel: RuntimeImageChannel;
  readonly version: string;
  readonly ghcrOwner: string;
  readonly dockerhubImage?: string;
  readonly includeDockerhub?: boolean;
  readonly includeFloating?: boolean;
};

export type ResolvedRuntimeImageTags = {
  readonly channel: RuntimeImageChannel;
  readonly version: string;
  readonly dockerhubImage: string | null;
  readonly ghcrImage: string;
  readonly runtimeTags: readonly string[];
  readonly slimTags: readonly string[];
};

const STABLE_VERSION_PATTERN =
  /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/;
const PRERELEASE_VERSION_PATTERN =
  /^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)-next\.[1-9][0-9]*$/;
const OWNER_PATTERN = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/;
const REPO_PATTERN = /^[a-z0-9.-]+\/[a-z0-9._/-]+$/;

/**
 * Resolve validated OCI image tags for v5 runtime and slim container images.
 *
 * Prerelease builds only ever tag `<version>`, `<version>-slim`, `next`, and
 * `next-slim`. Stable builds only ever tag `<version>`, `<version>-slim`,
 * `latest`, and `slim`.
 */
export function resolveRuntimeImageTags(
  input: ResolveRuntimeImageTagsInput
): ResolvedRuntimeImageTags {
  const normalizedVersion = input.version.trim().replace(/^v/, "");
  if (input.channel === "prerelease") {
    if (!PRERELEASE_VERSION_PATTERN.test(normalizedVersion)) {
      throw new Error(
        `Invalid prerelease image version "${input.version}". Expected X.Y.Z-next.N.`
      );
    }
  } else if (!STABLE_VERSION_PATTERN.test(normalizedVersion)) {
    throw new Error(
      `Invalid stable image version "${input.version}". Expected X.Y.Z without prerelease suffix.`
    );
  }

  const owner = input.ghcrOwner.trim().toLowerCase();
  if (!OWNER_PATTERN.test(owner)) {
    throw new Error(`Invalid GHCR owner "${input.ghcrOwner}".`);
  }

  const includeDockerhub = input.includeDockerhub ?? true;
  const includeFloating = input.includeFloating ?? true;
  const dockerhubImage = includeDockerhub
    ? input.dockerhubImage?.trim().toLowerCase() || "docker.io/hackdance/hack"
    : null;
  if (dockerhubImage && !REPO_PATTERN.test(dockerhubImage)) {
    throw new Error(`Invalid Docker Hub image repo "${dockerhubImage}".`);
  }

  const ghcrImage = `ghcr.io/${owner}/hack`;
  const repos = dockerhubImage ? [dockerhubImage, ghcrImage] : [ghcrImage];
  const floatingRuntimeTag = input.channel === "prerelease" ? "next" : "latest";
  const floatingSlimTag = input.channel === "prerelease" ? "next-slim" : "slim";

  const runtimeTagNames = includeFloating
    ? [normalizedVersion, floatingRuntimeTag]
    : [normalizedVersion];
  const slimTagNames = includeFloating
    ? [`${normalizedVersion}-slim`, floatingSlimTag]
    : [`${normalizedVersion}-slim`];

  const runtimeTags = repos.flatMap((repo) =>
    runtimeTagNames.map((tag) => `${repo}:${tag}`)
  );
  const slimTags = repos.flatMap((repo) =>
    slimTagNames.map((tag) => `${repo}:${tag}`)
  );

  return {
    channel: input.channel,
    version: normalizedVersion,
    dockerhubImage,
    ghcrImage,
    runtimeTags,
    slimTags,
  };
}

type MutableCliState = {
  channelRaw: string;
  version: string;
  ghcrOwner: string;
  includeDockerhub: boolean;
  includeFloating: boolean;
  githubOutput: string | null;
};

function readArgValue(
  argv: readonly string[],
  index: number,
  flag: string
): { readonly value: string; readonly nextIndex: number } | null {
  const token = argv[index] ?? "";
  if (token === flag) {
    return { value: argv[index + 1] ?? "", nextIndex: index + 1 };
  }
  if (token.startsWith(`${flag}=`)) {
    return { value: token.slice(flag.length + 1), nextIndex: index };
  }
  return null;
}

function applyCliToken(
  argv: readonly string[],
  index: number,
  state: MutableCliState
): number {
  const token = argv[index] ?? "";
  const channelArg = readArgValue(argv, index, "--channel");
  if (channelArg) {
    state.channelRaw = channelArg.value;
    return channelArg.nextIndex;
  }
  const versionArg = readArgValue(argv, index, "--version");
  if (versionArg) {
    state.version = versionArg.value;
    return versionArg.nextIndex;
  }
  const ownerArg = readArgValue(argv, index, "--ghcr-owner");
  if (ownerArg) {
    state.ghcrOwner = ownerArg.value;
    return ownerArg.nextIndex;
  }
  const outputArg = readArgValue(argv, index, "--github-output");
  if (outputArg) {
    state.githubOutput = outputArg.value;
    return outputArg.nextIndex;
  }
  if (token === "--no-dockerhub") {
    state.includeDockerhub = false;
    return index;
  }
  if (token === "--no-floating") {
    state.includeFloating = false;
    return index;
  }
  throw new Error(`Unknown argument: ${token}`);
}

function parseCliArgs(argv: readonly string[]): {
  readonly channel: RuntimeImageChannel;
  readonly version: string;
  readonly ghcrOwner: string;
  readonly includeDockerhub: boolean;
  readonly includeFloating: boolean;
  readonly githubOutput: string | null;
} {
  const state: MutableCliState = {
    channelRaw: "",
    version: "",
    ghcrOwner: process.env.GITHUB_REPOSITORY_OWNER ?? "hack-dance",
    includeDockerhub: true,
    includeFloating: true,
    githubOutput: null,
  };

  for (let i = 0; i < argv.length; i += 1) {
    if (!argv[i]) {
      continue;
    }
    i = applyCliToken(argv, i, state);
  }

  if (state.channelRaw !== "prerelease" && state.channelRaw !== "stable") {
    throw new Error(
      `Invalid --channel "${state.channelRaw}". Expected "prerelease" or "stable".`
    );
  }
  if (!state.version) {
    throw new Error("Missing required --version argument.");
  }

  return {
    channel: state.channelRaw,
    version: state.version,
    ghcrOwner: state.ghcrOwner,
    includeDockerhub: state.includeDockerhub,
    includeFloating: state.includeFloating,
    githubOutput: state.githubOutput,
  };
}

if (import.meta.main) {
  const args = parseCliArgs(Bun.argv.slice(2));
  const resolved = resolveRuntimeImageTags({
    channel: args.channel,
    version: args.version,
    ghcrOwner: args.ghcrOwner,
    includeDockerhub: args.includeDockerhub,
    includeFloating: args.includeFloating,
  });

  if (args.githubOutput) {
    const lines = [
      `version=${resolved.version}`,
      `dockerhub_image=${resolved.dockerhubImage ?? ""}`,
      `ghcr_image=${resolved.ghcrImage}`,
      `runtime_tags=${resolved.runtimeTags.join(" ")}`,
      `slim_tags=${resolved.slimTags.join(" ")}`,
      `runtime_tag_args=${resolved.runtimeTags.map((tag) => `--tag ${tag}`).join(" ")}`,
      `slim_tag_args=${resolved.slimTags.map((tag) => `--tag ${tag}`).join(" ")}`,
    ];
    await appendFile(args.githubOutput, `${lines.join("\n")}\n`, "utf8");
  }

  process.stdout.write(`${JSON.stringify(resolved, null, 2)}\n`);
}

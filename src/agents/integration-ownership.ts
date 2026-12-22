import { createHash } from "node:crypto";
import { lstat, rmdir, stat, unlink } from "node:fs/promises";
import { dirname } from "node:path";

import { ensureDir, writeTextFileIfChanged } from "../lib/fs.ts";
import { normalizeInstructionText } from "./instruction-source.ts";

/**
 * Ownership classification for standalone agent integration files that Hack
 * writes outside its own state directories: the `hack-cli` skill (Codex and
 * the shared `~/.ai/skills` root), the `/hack-init` skill (Claude and Codex),
 * and the Cursor `hack.mdc` rules file.
 *
 * Invariant: install and remove paths act only on files classified as
 * `hack-owned-current` or `hack-owned-prior`. Anything else is reported as
 * `preserved` with a closed, value-free reason and is left byte-identical.
 * Removal deletes only the owned file and removes its skill directory only
 * when that directory is then empty; it never deletes a directory tree.
 *
 * Classification and the following write or unlink are not atomic. A file
 * edited between the two steps can still be replaced; the window is one
 * read-then-write and matches the previous write-if-changed behavior.
 */

/** A standalone integration surface with a known render history. */
export type IntegrationSurface =
  | "hack-cli-skill"
  | "hack-init-skill"
  | "cursor-rules";

/** Why Hack left an existing file unchanged. Closed and value-free. */
export type IntegrationPreservedReason =
  | "customized-content"
  | "missing-ownership-marker"
  | "not-a-regular-file"
  | "unreadable";

export type IntegrationOwnership =
  | { readonly kind: "absent" }
  | { readonly kind: "hack-owned-current" }
  | { readonly kind: "hack-owned-prior" }
  | {
      readonly kind: "customized" | "unknown";
      readonly reason: IntegrationPreservedReason;
    };

/** Outcome of an ownership-gated install. */
export type OwnedInstallOutcome =
  | { readonly status: "created" | "updated" | "noop" }
  | {
      readonly status: "preserved";
      readonly reason: IntegrationPreservedReason;
      readonly message: string;
    };

/** Outcome of an ownership-gated remove. */
export type OwnedRemoveOutcome =
  | {
      readonly status: "removed";
      readonly retainedDirectory: boolean;
      readonly message?: string;
    }
  | { readonly status: "missing" }
  | {
      readonly status: "preserved";
      readonly reason: IntegrationPreservedReason;
      readonly message: string;
    };

/**
 * Fingerprints of every render Hack has shipped for each surface, from
 * v1.1.0 through the current `next` head. Computed with
 * {@link fingerprintIntegrationRender} over each release tag's own render
 * function. The CLI version line is normalized, so a version bump alone does
 * not need a new entry.
 *
 * Maintenance: when a guidance or template change alters a render, append
 * the new fingerprint here (the ownership test names it). Never remove an
 * entry; installed files from that release would become `customized`.
 */
const KNOWN_RENDER_FINGERPRINTS: Readonly<
  Record<IntegrationSurface, ReadonlySet<string>>
> = {
  "hack-cli-skill": new Set([
    "e79ed97ec0c1b8aab7a056dc", // v1.1.0
    "36c2ec948d3520d4f6bb9ef0", // v1.2.0..v1.10.2
    "f84ce8e3b30fb7ae4365c479", // v1.11.0
    "91d31bd53d7f32d2bbf039ee", // v1.12.0..v1.16.0
    "25dbc500c3e20d5f4f98a3f7", // v1.17.0..v1.17.1
    "a1494003445cb2663a09e271", // v1.18.0..v2.5.1
    "6e017e271ad25e6c71e945d2", // v3.0.0
    "f70e7c96ca0dd893a6a52bfa", // v3.1.0..v3.1.1
    "a8749bf2bb52b89265b92110", // v3.2.0..v3.3.1
    "ac27749acbeae164fa3a20eb", // v3.3.2
    "3a03bc195b5345310fdf896c", // v3.3.3..v3.3.4
    "6d56150fcd10ba1e0f5d186a", // v3.3.5
    "bc4b6c008ad35768e185557c", // v3.3.6
    "a8f34c60fcd22f9aca894acd", // v3.3.7
    "d644241f4fb227bf3bd9278b", // v3.4.0..v3.4.1
    "17c610e5d070ae55cb63070f", // v3.5.0
    "8765fbf95fa6fe48b35e0222", // v3.5.1..v3.5.2
    "9d5224d684b357b261c6a488", // v4.0.0..v4.0.2
    "4d58c2a166cdf6c14e32dc40", // v4.0.3
    "ac48ce815ba7efccc3f40e80", // v4.1.0..v4.2.1
    "b6465c18c6d4f41b30a600b8", // v5.0.0-next.1..v5.0.0-next.2
    "121d8f26374d24f2a09890a3", // v5.0.0-next.3..next
    "6449442a8f230412d4e5f9e7", // v5.0.0-next.4..next
    "c60f1fc7b1f6579fac892a54", // next: plugin-first agent setup (hack-mcp split)
    "d83da046cf7541ba30950880", // v5.0.0-next.4..next (offline env-matrix pointer)
    "0406c99877ff104fd57b4a14", // v5.0.0-next.4..next (runtime metadata backend scope)
    "08f0db2d0a1889e5b3ef707f", // v5.0.0-next.4..next (refresh-only setup sync)
    "257e3019713e8358981fd1af", // next: plugin-first agent setup + offline env-matrix pointer
    "e620e980660f0443df7732fe", // next: focused plugin skills (HACK-1131)
    "c75c5f5eb9fdcf6842ed1eda", // v5.0.0-next.4..next (--value-stdin secret entry)
    "680a52ef6737d979ed2d384b", // next: focused plugin skills + --value-stdin
    "eba974f66328605864507beb", // next: focused plugin skills + plugin-first agent setup
    "cf91ca873a00ad4743198e11", // next: plugin-first agent setup + refresh-only setup sync
    "0e99791aa0edfd1895e31748", // next: runtime metadata backend scope + refresh-only setup sync
    "c6cd8f369e902624f9a31d2c", // next: hack-init MCP prompt takes repoRoot (HACK-1137)
    "124ca278acd4be97747bac9b", // next: runtime metadata for authored projects
    "88900097f7eb18a752de31bb", // next: hack-init MCP prompt repoRoot + authored runtime metadata
    "e909706034f2780434920b9b", // next: lifecycle ignores via info/exclude (HACK-1278)
    "32d67ad37d8e43883c0febb7", // next: doctor --fix creates a missing .hack/.gitignore (HACK-1278)
    "f86b0f8e139cc45f518a8998", // af71a840: explicit integrations, no automatic freshness guidance
    "6dafad529aaf5b1b8b31496e", // HACK-2167: accurate env/output security guidance
    "37aa309a4918e62e24e397d8", // HACK-2167: accurate env/output security guidance
    "d36febde4c0ef56eb4f46ff3", // HACK-2166: value-free env listing guidance
    "884c592f76a62574ceb34914", // HACK-2468: opt-in logging stack guidance
    "6fcbcfe5f110d2cbf93ffa59", // Compose remote selection guidance
    "4777dd43a2a2f18738440fab", // next: native up returns at started; --wait keeps ready
    "6bb415ff977dfbcc8b3c37b0", // next: native up returns at started, merged with next ac4e3fca1
    "d6808d631741a42e53b5f4d4", // HACK-2914: two engines, two project formats, v5 commands
    "0704067ed4cf7d5ff152039c", // HACK-3074: hack init writes native format by default; --compose legacy
    "517b14897a2130d0ef589e12", // HACK-3259: do not read generated env/override files; use hack env explain
    "c40c0a442b298c6cf9ad3a70", // HACK-3252: up -d plus bounded readiness wait
    "6a2ce5f13d734adb01d976a6", // HACK-3252: accept successful one-shot readiness
    "9f4801b1cc386fba17d50b2a", // HACK-3540: raw Markdown .md docs entry paths and Hack VMM preview wording
    "db964f7321f5f7b826ced267", // Standard v5 automatic engine selection
    "90f942dd0ca91ffa3ea6d43b", // Linked worktree selection by project format
  ]),
  "hack-init-skill": new Set([
    "cd15fb6d8ed8e25071d05e75", // v3.1.0..v4.0.3
    "f8e3018bcb8546e802dfa19c", // v4.1.0..next
    "dde7ffb2975e3257395f9506", // next: conditional hack-mcp fallback
    "d8b5426211851f068d9a587b", // next: hack-init MCP prompt takes repoRoot (HACK-1137)
  ]),
  "cursor-rules": new Set([
    "6acabe0f41a9785374970d6c", // v1.1.0..v1.10.2
    "dd64dc0276b4d3d00dc834a1", // v1.11.0
    "3826578c171d37c14adbc009", // v1.12.0..v1.16.0
    "e4ec7279929a0b16b828e214", // v1.17.0..v2.5.1
    "d4f97375b9c53413ca03b280", // v3.0.0
    "aff2e807c6aba2edc9e36437", // v3.1.0..v3.3.1
    "5c6fd69638d0c05722b46ee3", // v3.3.2
    "902a8925af8025b36fc93d16", // v3.3.3..v3.3.4
    "b9f485c49dfdb9e888219f5f", // v3.3.5
    "5a3b17bf3e047a9006bb9865", // v3.3.6
    "44421716c31da9a073cbfd68", // v3.3.7
    "2dbd1bad4b98a0563774f744", // v3.4.0..v3.4.1
    "766c0879ffcd99a36a3520f9", // v3.5.0
    "af92b06b8c05405029e83e88", // v3.5.1..v3.5.2
    "868c6a1f6c0d9487fd8390cc", // v4.0.0..v4.0.2
    "592f8677dcb0ba2ea2ee0476", // v4.0.3
    "8e610ffc85d7e24490195be5", // v4.1.0..v4.2.1
    "01d7431b9a5caaba3ffd3463", // v5.0.0-next.1..v5.0.0-next.2
    "06cf6d0920afc1780b9946ba", // v5.0.0-next.3..next
    "cf0a31e197f9034485413674", // v5.0.0-next.4..next
    "77f4258cf2570443aee021fd", // next: plugin-first agent setup (hack-mcp split)
    "3a99c9097855f93808e482cb", // v5.0.0-next.4..next (offline env-matrix pointer)
    "e449b8956a07989244762940", // v5.0.0-next.4..next (runtime metadata backend scope)
    "19099625646d196aa0e8a0c0", // v5.0.0-next.4..next (refresh-only setup sync)
    "d70a44aea4651314956b48f2", // next: plugin-first agent setup + offline env-matrix pointer
    "ea46c0d85989de79dba95fd4", // next: focused plugin skills (HACK-1131)
    "29499060cad876931810b458", // v5.0.0-next.4..next (--value-stdin secret entry)
    "afa91b84e719bd416b9dfea3", // next: focused plugin skills + --value-stdin
    "270cd2b3fdcc325e04c76d43", // next: focused plugin skills + plugin-first agent setup
    "92ca4aa8f28ba1c93093c04a", // next: plugin-first agent setup + refresh-only setup sync
    "0b82281933af514de8a1b8b8", // next: runtime metadata backend scope + refresh-only setup sync
    "5dcd202fc7bc640895bd876c", // next: hack-init MCP prompt takes repoRoot (HACK-1137)
    "05f095e17267519ad3660da5", // next: runtime metadata for authored projects
    "07e49d3c2b05b93b6c49adfd", // next: hack-init MCP prompt repoRoot + authored runtime metadata
    "2255a7c877b17397c1a96a85", // next: lifecycle ignores via info/exclude (HACK-1278)
    "d09a7518bb0d26cdbbfaba52", // next: doctor --fix creates a missing .hack/.gitignore (HACK-1278)
    "653d1069201bf4e1d3095257", // af71a840: retained legacy rule renderer without freshness guidance
    "6669bc4f42a5bd9942631946", // HACK-2167: accurate env/output security guidance
    "184c83fdac4d052587059eda", // HACK-2167: accurate env/output security guidance
    "c60f5a6609978cbffda4cb6c", // HACK-2166: value-free env listing guidance
    "3e1bf59cba2968877f6411b8", // Compose remote selection guidance
    "18576b6709ec2c4dc6478daa", // next: native up returns at started; --wait keeps ready
    "8c9c67ab161e04a8e14c984c", // next: native up returns at started, merged with next ac4e3fca1
    "5876995e1dea99b9e370ccdd", // HACK-2914: two engines, two project formats, v5 commands
    "6d2bfd66fe611c562d07bf9a", // HACK-3074: hack init writes native format by default; --compose legacy
    "b2f0c7e285048899b6d10516", // HACK-3259: do not read generated env/override files; use hack env explain
    "4d7a972807947eecca920d32", // HACK-3252: up -d plus bounded readiness wait
    "6f566bacfd3724eab38fd00d", // HACK-3252: accept successful one-shot readiness
    "bd8d625a50210a081ccf8e52", // Standard v5 automatic engine selection
    "0351d4dbab7807f6c1f81ff7", // Linked worktree selection by project format
  ]),
};

/** Export the reviewed history for the standalone Rust CLI. */
export function knownIntegrationRenders(surface: IntegrationSurface): string[] {
  return [...KNOWN_RENDER_FINGERPRINTS[surface]];
}

/** Hack ownership markers that every render of a surface carries. */
const OWNERSHIP_MARKERS: Readonly<
  Record<IntegrationSurface, readonly RegExp[]>
> = {
  "hack-cli-skill": [/name:\s*hack-cli\b/i],
  "hack-init-skill": [/name:\s*hack-init\b/i],
  "cursor-rules": [/# BEGIN HACK INTEGRATION/, /# END HACK INTEGRATION/],
};

const CLI_VERSION_LINE = /(generated by hack CLI )v\S+?(;|\s)/g;

/**
 * Stable fingerprint of a render: normalized whitespace and a placeholder for
 * the generating CLI version.
 */
export function fingerprintIntegrationRender({
  text,
}: {
  readonly text: string;
}): string {
  return createHash("sha256")
    .update(normalizeForOwnership(text))
    .digest("hex")
    .slice(0, 24);
}

/** Whether a render fingerprint is in the known history for a surface. */
export function isKnownIntegrationRender({
  surface,
  text,
}: {
  readonly surface: IntegrationSurface;
  readonly text: string;
}): boolean {
  return KNOWN_RENDER_FINGERPRINTS[surface].has(
    fingerprintIntegrationRender({ text })
  );
}

/** Classify file content against the current render and known history. */
export function classifyIntegrationContent({
  surface,
  content,
  currentRender,
}: {
  readonly surface: IntegrationSurface;
  readonly content: string;
  readonly currentRender: string;
}): IntegrationOwnership {
  if (normalizeForOwnership(content) === normalizeForOwnership(currentRender)) {
    return { kind: "hack-owned-current" };
  }
  if (isKnownIntegrationRender({ surface, text: content })) {
    return { kind: "hack-owned-prior" };
  }
  const marked = OWNERSHIP_MARKERS[surface].every((marker) =>
    marker.test(content)
  );
  if (marked) {
    return { kind: "customized", reason: "customized-content" };
  }
  return { kind: "unknown", reason: "missing-ownership-marker" };
}

/** Classify the file at `path`. Symlinked files are judged by their target. */
export async function classifyIntegrationFile({
  surface,
  path,
  currentRender,
}: {
  readonly surface: IntegrationSurface;
  readonly path: string;
  readonly currentRender: string;
}): Promise<IntegrationOwnership> {
  const entry = await inspectPath({ path });
  if (entry === "absent") {
    return { kind: "absent" };
  }
  if (entry !== "file") {
    return { kind: "unknown", reason: "not-a-regular-file" };
  }
  let content: string;
  try {
    content = await Bun.file(path).text();
  } catch {
    return { kind: "unknown", reason: "unreadable" };
  }
  return classifyIntegrationContent({ surface, content, currentRender });
}

/** Fixed operator guidance for a preserved file. Contains no file content. */
export function describePreservedReason({
  reason,
  action,
}: {
  readonly reason: IntegrationPreservedReason;
  readonly action: "install" | "remove" | "sync";
}): string {
  const cause: Readonly<Record<IntegrationPreservedReason, string>> = {
    "customized-content":
      "it was edited after Hack wrote it or does not match a known Hack render",
    "missing-ownership-marker": "it has no Hack ownership marker",
    "not-a-regular-file": "it is not a regular file",
    unreadable: "it could not be read",
  };
  const nextSteps: Readonly<Record<typeof action, string>> = {
    install:
      "Move or delete it, then rerun setup to install the current version.",
    sync: "Move or delete it, then run `hack setup sync --install-missing` or the client's `hack setup` command to install the current version.",
    remove: "Delete it yourself if it is no longer needed.",
  };
  const next = nextSteps[action];
  return `Hack left this path unchanged because ${cause[reason]}. ${next}`;
}

/**
 * Write `render` to `path` only when the path is absent or Hack-owned.
 * Customized or unknown content is preserved byte-identical.
 */
export async function installOwnedIntegrationFile({
  surface,
  path,
  render,
}: {
  readonly surface: IntegrationSurface;
  readonly path: string;
  readonly render: string;
}): Promise<OwnedInstallOutcome> {
  const ownership = await classifyIntegrationFile({
    surface,
    path,
    currentRender: render,
  });
  if (ownership.kind === "customized" || ownership.kind === "unknown") {
    return {
      status: "preserved",
      reason: ownership.reason,
      message: describePreservedReason({
        reason: ownership.reason,
        action: "install",
      }),
    };
  }

  await ensureDir(dirname(path));
  const result = await writeTextFileIfChanged(path, render);
  if (ownership.kind === "absent") {
    return { status: "created" };
  }
  return { status: result.changed ? "updated" : "noop" };
}

/**
 * Remove a Hack-owned file. With `removeEmptyDirectory`, the containing
 * directory is removed only when it is empty afterwards; a symlinked
 * directory is unlinked as a link and its target is left untouched.
 */
export async function removeOwnedIntegrationFile({
  surface,
  path,
  currentRender,
  removeEmptyDirectory,
}: {
  readonly surface: IntegrationSurface;
  readonly path: string;
  readonly currentRender: string;
  readonly removeEmptyDirectory: boolean;
}): Promise<OwnedRemoveOutcome> {
  const ownership = await classifyIntegrationFile({
    surface,
    path,
    currentRender,
  });
  if (ownership.kind === "absent") {
    return { status: "missing" };
  }
  if (ownership.kind === "customized" || ownership.kind === "unknown") {
    return {
      status: "preserved",
      reason: ownership.reason,
      message: describePreservedReason({
        reason: ownership.reason,
        action: "remove",
      }),
    };
  }

  const directory = dirname(path);
  if (removeEmptyDirectory && (await isSymlink({ path: directory }))) {
    await unlink(directory);
    return { status: "removed", retainedDirectory: false };
  }

  await unlink(path);
  if (!removeEmptyDirectory) {
    return { status: "removed", retainedDirectory: false };
  }
  const removedDirectory = await removeDirectoryIfEmpty({ path: directory });
  if (removedDirectory) {
    return { status: "removed", retainedDirectory: false };
  }
  return {
    status: "removed",
    retainedDirectory: true,
    message:
      "Removed the Hack-owned SKILL.md and kept its directory because it holds other files.",
  };
}

function normalizeForOwnership(text: string): string {
  return normalizeInstructionText({ text }).replace(
    CLI_VERSION_LINE,
    "$1v<version>$2"
  );
}

async function inspectPath({
  path,
}: {
  readonly path: string;
}): Promise<"absent" | "file" | "other"> {
  try {
    const link = await lstat(path);
    if (!link.isSymbolicLink()) {
      return link.isFile() ? "file" : "other";
    }
  } catch (error: unknown) {
    if (errorCode(error) === "ENOENT") {
      return "absent";
    }
    return "other";
  }
  try {
    const target = await stat(path);
    return target.isFile() ? "file" : "other";
  } catch {
    // Dangling symlink: never write or unlink through it.
    return "other";
  }
}

async function isSymlink({
  path,
}: {
  readonly path: string;
}): Promise<boolean> {
  try {
    return (await lstat(path)).isSymbolicLink();
  } catch {
    return false;
  }
}

async function removeDirectoryIfEmpty({
  path,
}: {
  readonly path: string;
}): Promise<boolean> {
  try {
    await rmdir(path);
    return true;
  } catch (error: unknown) {
    const code = errorCode(error);
    if (code === "ENOTEMPTY" || code === "EEXIST") {
      return false;
    }
    throw error;
  }
}

function errorCode(error: unknown): string | undefined {
  if (typeof error !== "object" || error === null || !("code" in error)) {
    return;
  }
  const { code } = error;
  return typeof code === "string" ? code : undefined;
}

import { z } from "zod";
import { ClosedCliError } from "../lib/cli-result.ts";
import { NATIVE_IMAGE_ENSURE_TIMEOUT_MS } from "./native-image-policy.ts";
import { admitNativeProjectImages } from "./native-project-image-admission.ts";
import {
  type invokeNativeRuntime,
  NativeCacheImageRateLimitError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

type Client = {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly invoke: typeof invokeNativeRuntime;
};

export function pullRefused() {
  return new ClosedCliError(
    "Native pull could not verify the selected images. Check the project files and registry access before retrying."
  );
}

const digest = z.string().regex(/^sha256:[a-f0-9]{64}$/);
const receipt = z.strictObject({
  pinned_reference: z.string(),
  image_id: digest,
  archive_sha256: z.string().regex(/^[a-f0-9]{64}$/),
  archive_reused: z.boolean(),
  tag_resolution: z
    .strictObject({
      reference: z.string(),
      registry: z.string(),
      source_digest: digest,
      resolved_at_unix_seconds: z.number().int().nonnegative(),
      source: z.literal("registry"),
    })
    .nullish(),
  phase: z.literal("archive-verified"),
  platform: z.literal("linux/arm64"),
});

// The runtime owns name admission. Split its canonical reply only to bind
// the receipt to the exact requested registry, repository and source digest.
const NAMED =
  /^([a-z0-9.-]+(?::[0-9]+)?)\/([a-z0-9._/-]+)(?::([a-zA-Z0-9_][a-zA-Z0-9_.-]*))?(?:@(sha256:[a-f0-9]{64}))?$/;

function named(canonical?: string) {
  const match = canonical && canonical.length <= 512 && NAMED.exec(canonical);
  if (!(match && (match[3] || match[4]))) {
    throw pullRefused();
  }
  const [, registry, path, tag, pin] = match;
  const repository = `${registry}/${path}`;
  // A digest overrides a tag, including for registry hosts with a port.
  const reference = pin ? `${repository}@${pin}` : `${repository}:${tag}`;
  return { registry, repository, reference, pin };
}

type Image = ReturnType<typeof named>;

export async function selectCacheImages(
  opts: Client & { readonly references: readonly string[] }
) {
  const canonical = await admitNativeProjectImages({
    ...opts,
    specs: Object.fromEntries(
      opts.references.map((image, i) => [i, { image }])
    ),
  });
  const images = new Map<string, Image>();
  for (const raw of opts.references) {
    const image = named(canonical.get(raw));
    images.set(image.reference, image);
  }
  return [...images.values()];
}

function verified(image: Image, value: unknown) {
  const parsed = receipt.safeParse(value);
  if (!parsed.success) {
    throw pullRefused();
  }
  const { tag_resolution: tag, ...archive } = parsed.data;
  if (
    image.pin
      ? tag != null
      : !tag ||
        tag.reference !== image.reference ||
        tag.registry !== image.registry
  ) {
    throw pullRefused();
  }
  if (
    archive.pinned_reference !==
    `${image.repository}@${image.pin ?? tag?.source_digest}`
  ) {
    throw pullRefused();
  }
  return tag ? parsed.data : archive;
}

/** Registry I/O happens outside the checkout writer lock. A lost or
 * mismatched answer is final, even if earlier images were cached. */
export async function refreshCacheImages(
  opts: Client & {
    readonly images: readonly Image[];
    readonly flags: readonly string[];
    readonly current: () => Promise<void>;
  }
) {
  const results: ReturnType<typeof verified>[] = [];
  if (!opts.images.length) {
    await opts.current();
  }
  for (const image of opts.images) {
    await opts.current();
    const result = await opts
      .invoke({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: [
          "runtime",
          "cache-image",
          "--reference",
          image.reference,
          "--json",
          ...opts.flags,
        ],
        timeoutMs: NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
      })
      .catch(async (error: unknown) => {
        if (error instanceof NativeCacheImageRateLimitError) {
          // The refusal must still belong to this selection after registry I/O.
          await opts.current();
        }
        throw error;
      });
    await opts.current();
    results.push(verified(image, result));
  }
  return results;
}

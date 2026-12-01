import { join } from "node:path";
import { digest } from "./installer/integrity.ts";

const repository = "/repos/hack-dance/hack";
const apiRoot = `https://api.github.com${repository}/`;
const uploadsRoot = `https://uploads.github.com${repository}/`;
const attempts = 4;
const backoff = (attempt: number) => 1000 * 2 ** attempt;

type Sleep = (ms: number) => Promise<void>;
type Transport = (url: string, options: RequestInit) => Promise<Response>;
class Transient extends Error {}

/** Keep HTTP errors outside the transport catch so a permanent refusal stays permanent. */
export function releaseClient({
  token,
  deadline,
  transport = fetch,
  sleep = Bun.sleep,
}: {
  token: string;
  deadline?: AbortSignal;
  transport?: Transport;
  sleep?: Sleep;
}) {
  function checkDeadline() {
    if (deadline?.aborted) {
      throw new Error(
        "Publication deadline reached. Inspect the tag and release before choosing a new version."
      );
    }
  }

  async function request(
    url: string,
    options: RequestInit,
    allowMissing = false
  ) {
    const method = options.method ?? "GET";
    const location = `${method} ${new URL(url).pathname}`;
    checkDeadline();
    const timeout = AbortSignal.timeout(
      url.startsWith(uploadsRoot) ? 300_000 : 30_000
    );
    let response: Response;
    try {
      response = await transport(url, {
        ...options,
        headers: {
          ...options.headers,
          Authorization: `Bearer ${token}`,
          Accept: "application/vnd.github+json",
          "X-GitHub-Api-Version": "2022-11-28",
        },
        redirect: "error",
        signal: deadline ? AbortSignal.any([deadline, timeout]) : timeout,
      });
    } catch (cause) {
      checkDeadline();
      throw new Transient(`GitHub request interrupted: ${location}`, { cause });
    }
    if (allowMissing && response.status === 404) {
      await response.body?.cancel();
      return null;
    }
    if (!response.ok) {
      await response.body?.cancel();
      const message = `GitHub HTTP ${response.status}: ${location}`;
      throw response.status >= 500 || response.status === 408
        ? new Transient(message)
        : new Error(message);
    }
    // Losing the response body can also leave a committed write unacknowledged.
    const bytes = await response.text().catch((cause) => {
      checkDeadline();
      throw new Transient(`GitHub response interrupted: ${location}`, {
        cause,
      });
    });
    return JSON.parse(bytes) as unknown;
  }

  async function get(path: string, allowMissing = false) {
    for (let attempt = 1; ; attempt++) {
      try {
        return await request(apiRoot + path, {}, allowMissing);
      } catch (error) {
        if (!(error instanceof Transient) || attempt === attempts) {
          throw error;
        }
        await sleep(backoff(attempt - 1));
      }
    }
  }

  async function list(path: string) {
    const items: unknown[] = [];
    for (let page = 1; ; page++) {
      const batch = await get(`${path}?per_page=100&page=${page}`);
      if (!Array.isArray(batch)) {
        throw new Error(`Expected a GitHub list at ${path}`);
      }
      items.push(...batch);
      if (batch.length < 100) {
        return items;
      }
    }
  }

  return {
    get,
    list,
    json: (method: "POST" | "PATCH", path: string, data: object) =>
      request(apiRoot + path, {
        method,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(data),
      }),
    upload: (id: number, name: string, file: Blob) =>
      request(
        `${uploadsRoot}releases/${id}/assets?name=${encodeURIComponent(name)}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/octet-stream" },
          body: file,
        }
      ),
  };
}

type Client = ReturnType<typeof releaseClient>;
function object(raw: unknown): Record<string, unknown> {
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("Expected a GitHub object");
  }
  return raw as Record<string, unknown>;
}

function idOf(release: Record<string, unknown>) {
  const id = release.id;
  if (typeof id !== "number" || !Number.isSafeInteger(id) || id <= 0) {
    throw new Error("Invalid GitHub release ID");
  }
  return id;
}

async function findRelease(api: Client, tag: string) {
  const byTag = await api.get(`releases/tags/${tag}`, true);
  if (byTag !== null) {
    return object(byTag);
  }
  const matches = (await api.list("releases")).filter(
    (row) => object(row).tag_name === tag
  );
  if (matches.length > 1) {
    throw new Error(`Multiple releases claim ${tag}`);
  }
  return matches.length ? object(matches[0]) : null;
}

function requireRef(raw: unknown, tag: string, sha: string) {
  const ref = object(raw);
  const target = object(ref.object);
  if (
    ref.ref !== `refs/tags/${tag}` ||
    target.type !== "commit" ||
    target.sha !== sha
  ) {
    throw new Error(`Tag ${tag} does not point to expected commit ${sha}`);
  }
}

/** Only a successful exclusive POST grants ownership. A matching SHA alone never does. */
async function reserveTag(api: Client, tag: string, sha: string, sleep: Sleep) {
  for (let attempt = 1; ; attempt++) {
    try {
      requireRef(
        await api.json("POST", "git/refs", { ref: `refs/tags/${tag}`, sha }),
        tag,
        sha
      );
      return;
    } catch (error) {
      const ref = await api.get(`git/ref/tags/${tag}`, true);
      if (ref !== null) {
        requireRef(ref, tag, sha);
        throw new Error(
          `Cannot prove this run created ${tag}; inspect it before choosing a new version`
        );
      }
      if (!(error instanceof Transient) || attempt === attempts) {
        throw error;
      }
      await sleep(backoff(attempt - 1));
    }
  }
}

type LocalAsset = { name: string; size: number; digest: string; file: Blob };

function inspectAssets(
  rows: unknown[],
  expected: ReadonlyMap<string, LocalAsset>
) {
  const missing = new Map(expected);
  const settling: string[] = [];
  for (const row of rows) {
    const asset = object(row);
    if (typeof asset.name !== "string") {
      throw new Error("Missing GitHub asset name");
    }
    const local = missing.get(asset.name);
    if (!local) {
      throw new Error(`Unexpected or duplicate release asset: ${asset.name}`);
    }
    if (
      asset.state === "starter" &&
      asset.size === 0 &&
      asset.digest === null
    ) {
      throw new Error(
        `GitHub retained an empty starter asset: ${asset.name}. Inspect the draft.`
      );
    }
    if (
      local.size !== asset.size ||
      (asset.digest !== null && asset.digest !== local.digest)
    ) {
      throw new Error(
        `Release asset does not match the local set: ${asset.name}`
      );
    }
    missing.delete(asset.name);
    if (asset.state !== "uploaded" || asset.digest === null) {
      settling.push(asset.name);
    }
  }
  return { missing: [...missing.values()], settling };
}

type Step = {
  stage: "create" | "upload" | "publish" | "settle";
  detail?: string;
  apply?: () => Promise<void>;
};

/** Within this invocation only, reconcile each write against GitHub before repeating it. */
export async function publishDraft({
  api,
  tag,
  sha,
  title,
  notes,
  names,
  output,
  sleep = Bun.sleep,
}: {
  api: Client;
  tag: string;
  sha: string;
  title: string;
  notes: string;
  names: string[];
  output: string;
  sleep?: Sleep;
}) {
  const expected = new Map<string, LocalAsset>();
  for (const name of names) {
    const path = join(output, name);
    const file = Bun.file(path);
    expected.set(name, {
      name,
      file,
      size: file.size,
      digest: `sha256:${digest(path)}`,
    });
  }
  if (await findRelease(api, tag)) {
    throw new Error(`Refusing an existing release for ${tag}`);
  }
  await reserveTag(api, tag, sha, sleep);
  // Correlates a lost draft-create response with this process, even before we know its ID.
  const marker = `<!-- prerelease-publication ${crypto.randomUUID()} -->`;
  let releaseId: number | undefined;
  const uploaded = new Set<string>();
  let publishAcknowledged = false;
  let confirmDraftAbsence = false;

  async function observe(): Promise<Step | null> {
    // GitHub ignores target_commitish when the tag already exists. The ref is the target.
    requireRef(await api.get(`git/ref/tags/${tag}`), tag, sha);
    const release = await findRelease(api, tag);
    if (!release) {
      if (releaseId !== undefined || confirmDraftAbsence) {
        // A lost POST response can precede visibility in the authenticated list.
        confirmDraftAbsence = false;
        return { stage: "settle", detail: "draft visibility" };
      }
      return {
        stage: "create",
        apply: async () => {
          confirmDraftAbsence = true;
          const created = await api.json("POST", "releases", {
            tag_name: tag,
            target_commitish: sha,
            name: title,
            body: `${notes}\n\n${marker}`,
            draft: true,
            prerelease: true,
            make_latest: "false",
          });
          releaseId = idOf(object(created));
        },
      };
    }
    if (
      release.tag_name !== tag ||
      release.name !== title ||
      release.prerelease !== true ||
      typeof release.draft !== "boolean" ||
      typeof release.body !== "string" ||
      !release.body.endsWith(marker) ||
      (releaseId !== undefined && release.id !== releaseId)
    ) {
      throw new Error(
        `Release identity does not match this publication of ${tag}`
      );
    }
    const id = idOf(release);
    releaseId = id;
    const { missing, settling } = inspectAssets(
      await api.list(`releases/${id}/assets`),
      expected
    );
    const upload = missing.filter((asset) => !uploaded.has(asset.name));
    if (release.draft && upload.length) {
      return {
        stage: "upload",
        apply: async () => {
          for (const asset of upload) {
            await api.upload(id, asset.name, asset.file);
            uploaded.add(asset.name);
          }
        },
      };
    }
    if (missing.length || settling.length) {
      return {
        stage: "settle",
        detail: [...missing.map((asset) => asset.name), ...settling].join(", "),
      };
    }
    if (!release.draft) {
      return null;
    }
    if (publishAcknowledged) {
      return { stage: "settle", detail: "published release visibility" };
    }
    return {
      stage: "publish",
      apply: async () => {
        await api.json("PATCH", `releases/${id}`, {
          draft: false,
          make_latest: "false",
        });
        publishAcknowledged = true;
      },
    };
  }

  await reconcile(tag, observe, sleep);
}

async function reconcile(
  tag: string,
  observe: () => Promise<Step | null>,
  sleep: Sleep
) {
  const tries = new Map<Step["stage"], number>();
  let failure: { stage: Step["stage"]; error: unknown } | undefined;
  for (;;) {
    const step = await observe();
    if (!step) {
      return;
    }
    const count = tries.get(step.stage) ?? 0;
    if (
      failure?.stage === step.stage &&
      !(failure.error instanceof Transient)
    ) {
      throw failure.error;
    }
    if (count === (step.stage === "settle" ? 5 : attempts)) {
      throw new Error(
        `Could not confirm ${step.stage} for ${tag}${step.detail ? ` (${step.detail})` : ""}. Inspect the tag and release before choosing a new version.`,
        { cause: failure?.error }
      );
    }
    tries.set(step.stage, count + 1);
    if (!step.apply) {
      await sleep(5000);
      continue;
    }
    try {
      await step.apply();
      failure = undefined;
    } catch (error) {
      failure = { stage: step.stage, error };
      await sleep(backoff(count));
    }
  }
}

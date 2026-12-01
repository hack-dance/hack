import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { publishDraft, releaseClient } from "../scripts/prerelease-publish.ts";

const tag = "v5.0.0-next.1";
const sha = "a".repeat(40);
const publish = "PATCH releases/321";
const create = "POST releases";
const claim = "POST git/refs";
const upload = "POST releases/321/assets";
const byTag = `GET releases/tags/${tag}`;
const assetList = "GET releases/321/assets";
const ref = `GET git/ref/tags/${tag}`;
const names = ["bundle.tgz", "SHA256SUMS"];
const status = (code: number) => new Response(null, { status: code });

type Fault = (server: Server) => Response | undefined;
class Server {
  tagSha?: string;
  release?: Record<string, unknown>;
  assets: Record<string, unknown>[] = [];
  effects: string[] = [];
  reads: string[] = [];
  delays: number[] = [];
  before = new Map<string, Fault>();
  after = new Map<string, Fault>();
  readonly sleep = (ms: number) => {
    this.delays.push(ms);
    return Promise.resolve();
  };
  readonly transport = async (target: string, options: RequestInit) => {
    const url = new URL(target);
    const prefix = "/repos/hack-dance/hack/";
    expect(url.pathname.startsWith(prefix)).toBe(true);
    const path = url.pathname.slice(prefix.length);
    const key = `${options.method ?? "GET"} ${path}`;
    expect(url.origin).toBe(
      key === upload ? "https://uploads.github.com" : "https://api.github.com"
    );
    (options.method ? this.effects : this.reads).push(key);
    const fault = this.before.get(key)?.(this);
    if (fault) {
      return fault;
    }
    const result = await this.handle(key, url, options.body);
    return this.after.get(key)?.(this) ?? result;
  };

  private async handle(key: string, url: URL, body: RequestInit["body"]) {
    switch (key) {
      case claim: {
        if (this.tagSha) {
          return status(422);
        }
        expect(JSON.parse(String(body))).toEqual({
          ref: `refs/tags/${tag}`,
          sha,
        });
        this.tagSha = sha;
        return this.tagResponse();
      }
      case ref:
        return this.tagSha ? this.tagResponse() : status(404);
      case create:
        expect(this.tagSha).toBe(sha);
        expect(this.release).toBeUndefined();
        this.release = { ...JSON.parse(String(body)), id: 321 };
        expect(this.release).toMatchObject({
          tag_name: tag,
          target_commitish: sha,
          name: "Candidate",
          draft: true,
          prerelease: true,
          make_latest: "false",
        });
        return Response.json(this.release, { status: 201 });
      case byTag:
        return this.release?.draft === false
          ? Response.json(this.release)
          : status(404);
      case "GET releases":
        return Response.json(this.release ? [this.release] : []);
      case assetList:
        return Response.json(this.assets);
      case upload: {
        expect(this.release?.draft).toBe(true);
        if (!(body instanceof Blob)) {
          throw new Error("Expected upload bytes");
        }
        const name = url.searchParams.get("name");
        expect(this.assets.some((asset) => asset.name === name)).toBe(false);
        const asset = {
          name,
          size: body.size,
          state: "uploaded",
          digest: `sha256:${new Bun.CryptoHasher("sha256").update(await body.arrayBuffer()).digest("hex")}`,
        };
        this.assets.push(asset);
        return Response.json(asset, { status: 201 });
      }
      case publish:
        expect(this.release?.draft).toBe(true);
        expect(this.assets.map((asset) => asset.name)).toEqual(names);
        expect(JSON.parse(String(body))).toEqual({
          draft: false,
          make_latest: "false",
        });
        Object.assign(this.release ?? {}, { draft: false });
        return Response.json(this.release);
      default:
        throw new Error(`Unexpected fixture request ${key}`);
    }
  }

  private tagResponse() {
    return Response.json({
      ref: `refs/tags/${tag}`,
      object: { type: "commit", sha: this.tagSha },
    });
  }

  run(output: string, deadline?: AbortSignal) {
    return publishDraft({
      api: releaseClient({
        token: "fixture",
        deadline,
        sleep: this.sleep,
        transport: this.transport,
      }),
      tag,
      sha,
      title: "Candidate",
      notes: "Release notes",
      names,
      output,
      sleep: this.sleep,
    });
  }
}

function once(fault: Fault): Fault {
  let fired = false;
  return (server) => {
    if (fired) {
      return;
    }
    fired = true;
    return fault(server);
  };
}

describe("prerelease publication against a mocked GitHub API", () => {
  let output: string;
  let server: Server;
  beforeEach(async () => {
    output = await mkdtemp(join(tmpdir(), "hack-prerelease-publish-"));
    server = new Server();
    for (const name of names) {
      await Bun.write(join(output, name), `fixture for ${name}`);
    }
  });
  afterEach(() => rm(output, { recursive: true, force: true }));

  test("504 on publish PATCH retries the same draft after checking the tag and assets", async () => {
    server.before.set(
      publish,
      once(() => status(504))
    );
    await server.run(output);
    expect(server.effects).toEqual([
      claim,
      create,
      upload,
      upload,
      publish,
      publish,
    ]);
    expect(server.delays).toEqual([1000]);
    expect(server.release?.draft).toBe(false);
  });

  test("503 on draft create attaches to the expected SHA reserved in this invocation", async () => {
    server.before.set(
      create,
      once(() => status(503))
    );
    await server.run(output);
    expect(server.effects).toEqual([
      claim,
      create,
      create,
      upload,
      upload,
      publish,
    ]);
  });

  test("timeout after creating the draft recovers its ID from the release list", async () => {
    server.after.set(
      create,
      once(() => {
        throw new DOMException("Timed out", "TimeoutError");
      })
    );
    await server.run(output);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });

  test("504 after publishing succeeds on read-back, including a transient GET failure", async () => {
    server.after.set(
      publish,
      once(() => {
        server.before.set(
          byTag,
          once(() => status(502))
        );
        return status(504);
      })
    );
    await server.run(output);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
    expect(server.reads.slice(-3)).toEqual([byTag, byTag, assetList]);
  });

  test("a normalized target_commitish uses the immutable git ref to verify the target", async () => {
    server.after.set(
      create,
      once((s) => {
        Object.assign(s.release ?? {}, { target_commitish: "next" });
        return undefined;
      })
    );
    await server.run(output);
    expect(server.release?.draft).toBe(false);
  });

  test("a delayed draft listing after an ambiguous create receives a settling read before another POST", async () => {
    server.after.set(
      create,
      once((s) => {
        s.before.set(
          "GET releases",
          once(() => Response.json([]))
        );
        return status(504);
      })
    );
    await server.run(output);
    expect(server.delays).toEqual([1000, 5000]);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });

  test("a publication deadline aborting a PATCH stops further requests with inspection guidance", async () => {
    const deadline = new AbortController();
    server.before.set(publish, () => {
      deadline.abort();
      throw new DOMException("Timed out", "TimeoutError");
    });
    await expect(server.run(output, deadline.signal)).rejects.toThrow(
      "Publication deadline reached. Inspect the tag and release"
    );
    expect(server.release?.draft).toBe(true);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });

  test("an interrupted upload that leaves an empty starter names the stuck file and keeps the draft", async () => {
    server.before.set(
      upload,
      once((s) => {
        s.assets.push({
          name: names[0],
          size: 0,
          digest: null,
          state: "starter",
        });
        return status(502);
      })
    );
    await expect(server.run(output)).rejects.toThrow(
      "retained an empty starter asset: bundle.tgz"
    );
    expect(server.release?.draft).toBe(true);
    expect(server.effects).toEqual([claim, create, upload]);
  });

  test("a lost upload response resumes with only the missing file", async () => {
    server.after.set(
      upload,
      once(() => status(503))
    );
    await server.run(output);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });

  test("persistent PATCH 5xx leaves the draft and exhausts a finite budget", async () => {
    server.before.set(publish, () => status(503));
    await expect(server.run(output)).rejects.toThrow(
      "Could not confirm publish"
    );
    expect(server.effects).toEqual([
      claim,
      create,
      upload,
      upload,
      ...new Array(4).fill(publish),
    ]);
    expect(server.delays).toEqual([1000, 2000, 4000, 8000]);
    expect(server.release?.draft).toBe(true);
    expect(server.tagSha).toBe(sha);
  });

  test("permanent PATCH refusal reads back once and keeps the draft", async () => {
    server.before.set(publish, () => status(403));
    await expect(server.run(output)).rejects.toThrow("HTTP 403");
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
    expect(server.release?.draft).toBe(true);
  });

  test.each([
    sha,
    "b".repeat(40),
  ])("a fresh invocation refuses an occupied tag at %s", async (existing) => {
    server.tagSha = existing;
    await expect(server.run(output)).rejects.toThrow(
      existing === sha
        ? "Cannot prove this run created"
        : "does not point to expected commit"
    );
    expect(server.effects).toEqual([claim]);
    expect(server.tagSha).toBe(existing);
  });

  test("a fresh run refuses a draft visible only on the second release-list page", async () => {
    const transport = async (url: string, options: RequestInit) => {
      if (url.includes("releases?")) {
        const page = new URL(url).searchParams.get("page");
        return Response.json(
          page === "1"
            ? new Array(100).fill({ tag_name: "unrelated" })
            : [{ tag_name: tag, draft: true }]
        );
      }
      return server.transport(url, options);
    };
    await expect(
      publishDraft({
        api: releaseClient({
          token: "fixture",
          transport,
          sleep: server.sleep,
        }),
        tag,
        sha,
        title: "Candidate",
        notes: "",
        names,
        output,
        sleep: server.sleep,
      })
    ).rejects.toThrow("Refusing an existing release");
    expect(server.effects).toEqual([]);
  });

  test("a 5xx before tag creation may retry the exclusive POST after observing absence", async () => {
    server.before.set(
      claim,
      once(() => status(503))
    );
    await server.run(output);
    expect(server.effects).toEqual([
      claim,
      claim,
      create,
      upload,
      upload,
      publish,
    ]);
  });

  test("a lost reservation response and same-SHA tag do not grant ownership", async () => {
    server.after.set(
      claim,
      once(() => status(504))
    );
    await expect(server.run(output)).rejects.toThrow(
      "Cannot prove this run created"
    );
    expect(server.effects).toEqual([claim]);
  });

  test("a tag observed at the wrong SHA after a transient create refuses further writes", async () => {
    server.before.set(
      create,
      once((s) => {
        s.tagSha = "c".repeat(40);
        return status(504);
      })
    );
    await expect(server.run(output)).rejects.toThrow(
      "does not point to expected commit"
    );
    expect(server.effects).toEqual([claim, create]);
  });

  test.each([
    "name",
    "tag_name",
    "prerelease",
    "id",
    "body",
  ])("a lost PATCH response cannot certify mismatched %s", async (field) => {
    server.after.set(
      publish,
      once((s) => {
        Object.assign(s.release ?? {}, { [field]: "different" });
        return status(504);
      })
    );
    await expect(server.run(output)).rejects.toThrow("identity does not match");
  });

  test.each([
    { size: 0 },
    { digest: "sha256:wrong" },
  ])("verification rejects mismatched asset bytes", async (change) => {
    server.after.set(
      upload,
      once((s) => {
        Object.assign(s.assets[0] ?? {}, change);
        return undefined;
      })
    );
    await expect(server.run(output)).rejects.toThrow(
      "does not match the local set"
    );
    expect(server.release?.draft).toBe(true);
  });

  test("an acknowledged asset with a missing or settling digest is polled without re-upload", async () => {
    let reads = 0;
    server.before.set(assetList, (s) => {
      if (s.assets.length && ++reads <= 3) {
        const first = s.assets[0];
        return Response.json([
          ...s.assets.slice(1),
          ...([
            [],
            [{ ...first, state: "starter" }],
            [{ ...first, digest: null }],
          ][reads - 1] ?? []),
        ]);
      }
    });
    await server.run(output);
    expect(server.delays).toEqual([5000, 5000, 5000]);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });

  test("partial published assets on read-back fail after five settling waits", async () => {
    server.after.set(
      publish,
      once((s) => {
        s.assets.pop();
        return status(504);
      })
    );
    await expect(server.run(output)).rejects.toThrow(
      `Could not confirm settle for ${tag} (SHA256SUMS)`
    );
    expect(server.delays).toEqual([1000, ...new Array(5).fill(5000)]);
    expect(server.effects).toEqual([claim, create, upload, upload, publish]);
  });
});

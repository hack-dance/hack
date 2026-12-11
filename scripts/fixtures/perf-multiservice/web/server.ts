import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const port = Number(process.env.PORT ?? "3000");
const apiUrl = process.env.API_URL ?? "http://api:3001";
const generatedDir = "/app/shared/generated";

function readSampleManifestCount(): number {
  if (!existsSync(generatedDir)) {
    return 0;
  }
  const manifestPath = join(generatedDir, "manifest.json");
  if (existsSync(manifestPath)) {
    const parsed = JSON.parse(readFileSync(manifestPath, "utf8")) as {
      fileCount?: number;
    };
    if (typeof parsed.fileCount === "number") {
      return parsed.fileCount;
    }
  }
  return readdirSync(generatedDir).length;
}

const generatedFiles = readSampleManifestCount();

Bun.serve({
  hostname: "0.0.0.0",
  port,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/marker") {
      const upstream = await fetch(`${apiUrl}/marker`, {
        method: request.method,
        body: request.method === "POST" ? await request.text() : undefined,
        signal: AbortSignal.timeout(3000),
      });
      return new Response(await upstream.text(), {
        status: upstream.status,
        headers: { "content-type": "application/json" },
      });
    }
    try {
      const upstream = await fetch(`${apiUrl}/health`, {
        signal: AbortSignal.timeout(2500),
      });
      if (!upstream.ok) {
        return Response.json(
          { ok: false, upstreamStatus: upstream.status },
          { status: 503 }
        );
      }
      const health = (await upstream.json()) as Record<string, unknown>;
      return Response.json({
        ok: true,
        generatedFiles,
        api: health,
      });
    } catch (error) {
      return Response.json(
        { ok: false, error: String(error) },
        { status: 503 }
      );
    }
  },
});

console.log(`web listening on :${port} (generatedFiles=${generatedFiles})`);

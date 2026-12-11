import { existsSync, readdirSync } from "node:fs";
import { connect } from "node:net";
import { SQL } from "bun";

const port = Number(process.env.PORT ?? "3001");
const databaseUrl =
  process.env.DATABASE_URL ?? "postgres://app:app@db:5432/app";
const redisHost = process.env.REDIS_HOST ?? "cache";
const redisPort = Number(process.env.REDIS_PORT ?? "6379");

const sql = new SQL(databaseUrl);

function pingRedis(): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = connect({ host: redisHost, port: redisPort });
    let settled = false;
    const finish = (ok: boolean): void => {
      if (!settled) {
        settled = true;
        socket.destroy();
        resolve(ok);
      }
    };
    socket.setTimeout(1500, () => finish(false));
    socket.on("error", () => finish(false));
    socket.on("connect", () => {
      socket.write("*1\r\n$4\r\nPING\r\n");
    });
    socket.on("data", (chunk) => {
      finish(chunk.toString("utf8").includes("PONG"));
    });
  });
}

function countBuiltModules(): number {
  const dir = "/srv/src/generated";
  if (!existsSync(dir)) {
    return 0;
  }
  return readdirSync(dir).length;
}

const builtModuleDirs = countBuiltModules();

Bun.serve({
  hostname: "0.0.0.0",
  port,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/health") {
      try {
        const rows =
          await sql`SELECT COUNT(*)::int AS count FROM perf_migrations`;
        const redisOk = await pingRedis();
        const count = Number(rows[0]?.count ?? 0);
        if (!redisOk || count < 1) {
          return Response.json(
            { ok: false, redisOk, migrations: count },
            { status: 503 }
          );
        }
        return Response.json({
          ok: true,
          migrations: count,
          redisOk,
          builtModuleDirs,
        });
      } catch (error) {
        return Response.json(
          { ok: false, error: String(error) },
          { status: 503 }
        );
      }
    }
    if (url.pathname === "/marker" && request.method === "POST") {
      const value = (await request.text()).trim();
      if (!/^[a-f0-9]{8,64}$/.test(value)) {
        return new Response("invalid marker", { status: 400 });
      }
      await sql`INSERT INTO perf_markers (token) VALUES (${value}) ON CONFLICT (token) DO NOTHING`;
      return Response.json({ ok: true, token: value });
    }
    if (url.pathname === "/marker" && request.method === "GET") {
      const rows = await sql`SELECT token FROM perf_markers ORDER BY token`;
      return Response.json({
        ok: true,
        tokens: rows.map((row: { token: string }) => row.token),
      });
    }
    return new Response("not found", { status: 404 });
  },
});

console.log(`api listening on :${port} (builtModuleDirs=${builtModuleDirs})`);

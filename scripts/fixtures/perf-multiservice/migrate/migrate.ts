import { SQL } from "bun";

const databaseUrl =
  process.env.DATABASE_URL ?? "postgres://app:app@db:5432/app";
const sql = new SQL(databaseUrl);

await sql`
  CREATE TABLE IF NOT EXISTS perf_migrations (
    id TEXT PRIMARY KEY,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
  )
`;
await sql`
  CREATE TABLE IF NOT EXISTS perf_markers (
    token TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
  )
`;
await sql`
  INSERT INTO perf_migrations (id)
  VALUES ('0001_init')
  ON CONFLICT (id) DO NOTHING
`;

await sql.close();
console.log("migrations applied");

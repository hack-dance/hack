import { expect, test } from "bun:test";
import { portableMultiserviceCompose } from "./scenarios/portable-multiservice.ts";

test("portable app waits for PostgreSQL to accept TCP connections after initialization", () => {
  const { app, db } = portableMultiserviceCompose({
    name: "fixture",
    bunImage: "app-image",
    postgresImage: "db-image",
  }).services;

  expect(app.depends_on.db.condition).toBe("service_healthy");
  expect(app.command[2]).toContain(`@db:5432/${db.environment.POSTGRES_DB}`);
  expect(db.healthcheck.test).toEqual([
    "CMD",
    "pg_isready",
    "-h",
    "127.0.0.1",
    "-p",
    "5432",
    "-U",
    "postgres",
    "-d",
    db.environment.POSTGRES_DB,
  ]);
});

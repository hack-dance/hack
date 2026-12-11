# Multi-service performance benchmark fixture

A repeatable, larger project shape for `scripts/benchmark-native-perf.ts`:

- **6 services:** Postgres (`db`), Redis (`cache`), one-shot schema migration (`migrate`),
  a Dockerfile-built API (`api`), a background worker (`worker`), and a bind-mounted web
  server (`web`) that verifies API + DB + Redis + generated source tree readiness.
- **Build step:** `api` builds from `api/Dockerfile` using `oven/bun:1.4.4-slim` and
  bundles its server plus generated modules inside the build context (`bun build`),
  exercising BuildKit, context hashing, and build-cache reuse on both Native and Compose.
- **Many files:** `scripts/benchmark-native-perf.ts` materializes a deterministic tree of
  1,500 files across 30 directories under `shared/generated/` when copying the fixture to
  an isolated benchmark workspace (keeping the repository clean while exercising VirtioFS
  and bind-mount file density).

Copy this directory outside the repository before running it manually.

import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readProjectEngine } from "../src/cli/runtime-engine-selection.ts";
import { warnLocalDirectoriesNotApplied } from "../src/lib/local-directories-project.ts";
import { inspectProjectInputsAtRoot } from "../src/lib/project-input-selection.ts";
import {
  type ProjectSettings,
  readNativeProjectListing,
  readProjectSettings,
} from "../src/lib/project-settings.ts";
import { resolveSessionsMuxMode } from "../src/mux/mux-config.ts";
import { restoreEnv } from "./helpers/env.ts";

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

/** The same settings, written once in each format. */
const SETTINGS = {
  min_cli_version: "0.1.0",
  dev_host: "acme-web.example.test",
  runtime: { engine: "native" },
  internal: {
    dns: true,
    tls: false,
    extra_hosts: { "db.example.test": "10.0.0.5" },
  },
  oauth: { enabled: true, tld: "example.test" },
  sessions: { mux: "none" },
  logs: { follow_backend: "loki", clear_on_down: true },
  tools: { node: { bins: ["node"], version: ">=22" } },
  requires: {
    vpn: { check: ["vpn", "status"], login: ["vpn", "up"], tools: ["node"] },
  },
  native: { startTimeoutSeconds: 120 },
  localDirectories: ["node_modules"],
};

async function project(
  file: "hack.config.json" | "hack.project.json",
  document: Record<string, unknown>,
  compose = false
): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-settings-")));
  roots.push(root);
  await mkdir(join(root, ".hack"));
  await writeFile(join(root, ".hack", file), JSON.stringify(document));
  if (compose) {
    await writeFile(join(root, ".hack/docker-compose.yml"), "services: {}\n");
  }
  return root;
}

async function settingsAt(root: string) {
  return await readProjectSettings(
    await inspectProjectInputsAtRoot({ projectRoot: root })
  );
}

function comparable(settings: ProjectSettings) {
  const { configPath: _path, ...rest } = settings;
  return rest;
}

test("legacy and native files with the same settings read the same", async () => {
  const legacy = await settingsAt(
    await project("hack.config.json", { name: "acme-web", ...SETTINGS }, true)
  );
  const nativeConfig = await settingsAt(
    await project("hack.config.json", {
      schema_version: 1,
      name: "acme-web",
      ...SETTINGS,
    })
  );
  const nativeProject = await settingsAt(
    await project("hack.project.json", {
      schema_version: 1,
      name: "acme-web",
      ...SETTINGS,
    })
  );
  expect(legacy?.format).toBe("legacy");
  expect(nativeConfig?.format).toBe("native");
  expect(nativeProject?.format).toBe("native");
  if (!(legacy && nativeConfig && nativeProject)) {
    throw new Error("expected settings for all three projects");
  }
  expect(comparable(nativeConfig.settings)).toEqual(
    comparable(legacy.settings)
  );
  expect(comparable(nativeProject.settings)).toEqual(
    comparable(legacy.settings)
  );
  expect(legacy.settings.devHost).toBe("acme-web.example.test");
  expect(legacy.settings.sessions?.mux).toBe("none");
  expect(legacy.settings.prerequisites?.config?.tools.has("node")).toBe(true);
  expect(legacy.settings.localDirectories).toEqual(["node_modules"]);
});

test("native workload and non-settings keys never reach the settings parser", async () => {
  const root = await project("hack.project.json", {
    schema_version: 1,
    name: "acme-web",
    services: { web: { image: "acme/web:1" } },
    lifecycle: { processes: [{ name: "x", command: "x" }] },
  });
  const read = await settingsAt(root);
  expect(read?.format).toBe("native");
  expect(read?.settings.name).toBe("acme-web");
  expect(read?.settings.parseError).toBeUndefined();
  expect(Object.hasOwn(read?.settings ?? {}, "lifecycle")).toBe(false);
});

test("a conflict or an empty root has no settings", async () => {
  const conflict = await project("hack.project.json", {
    schema_version: 1,
    name: "acme-web",
  });
  await writeFile(join(conflict, ".hack/hack.config.json"), "{}");
  expect(await settingsAt(conflict)).toBeNull();
  const empty = await realpath(await mkdtemp(join(tmpdir(), "hack-settings-")));
  roots.push(empty);
  expect(await settingsAt(empty)).toBeNull();
});

test("the runtime engine reads either native file", async () => {
  for (const file of ["hack.config.json", "hack.project.json"] as const) {
    const root = await project(file, {
      schema_version: 1,
      name: "acme-web",
      runtime: { engine: "native" },
    });
    expect(
      await readProjectEngine(
        await inspectProjectInputsAtRoot({ projectRoot: root })
      )
    ).toBe("native");
  }
});

test("a native document's localDirectories is reported as not applied", async () => {
  for (const file of ["hack.config.json", "hack.project.json"] as const) {
    const root = await project(file, {
      schema_version: 1,
      name: "acme-web",
      localDirectories: ["node_modules"],
    });
    const lines: string[] = [];
    await warnLocalDirectoriesNotApplied({
      projectRoot: root,
      kind: "authored",
      warn: (line) => lines.push(line),
    });
    expect(lines).toHaveLength(1);
  }
});

test("sessions.mux from settings wins over global, and the env var wins over both", async () => {
  const saved = process.env.HACK_SESSIONS_MUX;
  try {
    Reflect.deleteProperty(process.env, "HACK_SESSIONS_MUX");
    expect(
      await resolveSessionsMuxMode({ settings: { sessions: { mux: "none" } } })
    ).toBe("none");
    process.env.HACK_SESSIONS_MUX = "tmux";
    expect(
      await resolveSessionsMuxMode({ settings: { sessions: { mux: "none" } } })
    ).toBe("tmux");
  } finally {
    restoreEnv("HACK_SESSIONS_MUX", saved);
  }
});

test("readNativeProjectListing reads native dependency objects for activation (HACK-3022)", async () => {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-settings-")));
  roots.push(root);
  const file = join(root, "hack.config.json");
  await writeFile(
    file,
    `${JSON.stringify({
      schema_version: 1,
      name: "acme",
      services: {
        web: {
          image: "web:1",
          profiles: ["full"],
          depends_on: [
            { service: "db", condition: "started" },
            { job: "migrate", condition: "completed_successfully" },
          ],
        },
        db: { image: "db:1", profiles: ["full"] },
      },
      jobs: { migrate: { image: "web:1" } },
    })}\n`
  );

  const listing = await readNativeProjectListing(file);

  expect(listing?.services).toEqual(["db", "web"]);
  expect(listing?.jobs).toEqual(["migrate"]);
  expect(listing?.activation.profiles).toEqual({
    web: ["full"],
    db: ["full"],
  });
  expect(listing?.activation.requiredDependencies).toEqual({
    web: ["db"],
    db: [],
  });
});

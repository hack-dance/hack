import { expect, test } from "bun:test";
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, posix, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { YAML } from "bun";

type ComposeService = {
  readonly user?: string;
  readonly image?: string;
  readonly command?: string | readonly string[];
  readonly build?: { readonly context?: string };
  readonly cpus?: number;
  readonly mem_limit?: string;
  readonly profiles?: readonly string[];
  readonly volumes?: readonly string[];
  readonly privileged?: boolean;
  readonly ports?: readonly string[];
  readonly labels?: Record<string, string>;
  readonly networks?: readonly string[];
};

type ComposeConfig = {
  readonly name?: string;
  readonly services?: Record<string, ComposeService>;
};

type BindMount = { readonly source: string; readonly target: string };

const repoComposeDirectory = fileURLToPath(
  new URL("../.hack", import.meta.url)
);
// `.hack/docs/dev.sh` starts Next in this directory of the docs container.
const CONTAINER_SITE = "/app/site";
const SITE_SOURCES = new Bun.Glob("**/*.{ts,tsx,js,jsx,mjs}");
// Tests run on the host from the checkout; Next never compiles them.
const TEST_FILE = /\.test\.[jt]sx?$/;
const transpiler = new Bun.Transpiler({ loader: "tsx" });

function isInside(directory: string, path: string): boolean {
  return !relative(directory, path).startsWith("..");
}

function bindMounts(
  composeDirectory: string,
  volumes: readonly string[]
): BindMount[] {
  // A named volume has no leading "."; it holds generated output, not checkout files.
  return volumes
    .filter((volume) => volume.startsWith("."))
    .map((volume) => {
      const [source = "", target = ""] = volume.split(":");
      return { source: resolve(composeDirectory, source), target };
    });
}

/** The checkout file a container path shows, when a bind mount provides one. */
function checkoutFileAt(
  mounts: readonly BindMount[],
  containerPath: string
): string | undefined {
  for (const mount of mounts) {
    if (isInside(mount.target, containerPath)) {
      const file = join(
        mount.source,
        posix.relative(mount.target, containerPath)
      );
      if (existsSync(file)) {
        return file;
      }
    }
  }
  return;
}

function declaresWorkspaces(manifest: string): boolean {
  const parsed: unknown = JSON.parse(readFileSync(manifest, "utf8"));
  return (
    typeof parsed === "object" &&
    parsed !== null &&
    "workspaces" in parsed &&
    parsed.workspaces !== null
  );
}

/**
 * Next roots Turbopack at the outermost directory above the app whose
 * package.json declares `workspaces`, else at the app and its lockfile
 * (next/dist/lib/find-root.js). Turbopack resolves nothing outside that root,
 * so a mounted file beyond it is still "Module not found".
 */
function turbopackRoot(mounts: readonly BindMount[]): string {
  let root = CONTAINER_SITE;
  let directory = CONTAINER_SITE;
  while (directory !== "/") {
    directory = posix.dirname(directory);
    const manifest = checkoutFileAt(
      mounts,
      posix.join(directory, "package.json")
    );
    if (manifest !== undefined && declaresWorkspaces(manifest)) {
      root = directory;
    }
  }
  return root;
}

function importedFile(importer: string, specifier: string): string {
  try {
    return Bun.resolveSync(specifier, dirname(importer));
  } catch {
    return resolve(dirname(importer), specifier);
  }
}

/**
 * Relative imports in the site sources the docs service mounts that leave the
 * site and that its dev server cannot resolve inside the container.
 */
async function unresolvedDocsImports(input: {
  readonly composeDirectory: string;
  readonly service: ComposeService | undefined;
}): Promise<string[]> {
  const composeDirectory = realpathSync(input.composeDirectory);
  const site = resolve(composeDirectory, input.service?.build?.context ?? "");
  const mounts = bindMounts(composeDirectory, input.service?.volumes ?? []);
  const root = turbopackRoot(mounts);
  const problems: string[] = [];
  for (const mount of mounts) {
    if (
      !(isInside(site, mount.source) && statSync(mount.source).isDirectory())
    ) {
      continue;
    }
    for await (const name of SITE_SOURCES.scan(mount.source)) {
      if (TEST_FILE.test(name)) {
        continue;
      }
      const importer = join(mount.source, name);
      const containerDirectory = posix.dirname(posix.join(mount.target, name));
      const source = await Bun.file(importer).text();
      for (const { path: specifier } of transpiler.scanImports(source)) {
        if (!specifier.startsWith(".")) {
          continue;
        }
        const imported = importedFile(importer, specifier);
        if (isInside(site, imported)) {
          continue;
        }
        const containerPath = posix.resolve(
          containerDirectory,
          relative(dirname(importer), imported)
        );
        const label = `${relative(dirname(site), importer)} imports ${specifier}`;
        if (checkoutFileAt(mounts, containerPath) !== imported) {
          problems.push(`${label}: no docs volume provides ${containerPath}`);
        } else if (!isInside(root, containerPath)) {
          problems.push(
            `${label}: ${containerPath} is outside the Turbopack root ${root}`
          );
        }
      }
    }
  }
  return problems.sort();
}

async function readComposeConfig(): Promise<ComposeConfig> {
  const text = await Bun.file(
    new URL("../.hack/docker-compose.yml", import.meta.url)
  ).text();
  return YAML.parse(text) as ComposeConfig;
}

test("repo runtime keeps local dependencies and an opt-in isolated toolchain", async () => {
  const compose = await readComposeConfig();

  expect(compose.name).toBe("hack-cli");
  expect(Object.keys(compose.services ?? {})).toEqual([
    "docs",
    "deps",
    "toolchain",
  ]);

  const deps = compose.services?.deps;
  expect(deps?.command).toBe("bun install --frozen-lockfile");
  expect(deps?.image).toBe("oven/bun:1.4.4");
  expect(deps?.user).toBe("${HACK_DEPS_USER:-65534:65534}");
  expect(deps?.volumes).toEqual(["..:/app"]);
  expect(deps?.profiles).toEqual(["deps"]);
  expect(deps?.networks).toEqual(["default"]);
  expect(deps?.labels).toBeUndefined();
  const toolchain = compose.services?.toolchain;
  expect(toolchain?.profiles).toEqual(["toolchain"]);
  expect(toolchain?.volumes).toContain(
    "toolchain_dependencies:/app/node_modules"
  );
  expect(toolchain?.volumes).toContain("toolchain_dist:/app/dist");
  expect(toolchain?.ports).toBeUndefined();
  expect(toolchain?.privileged).toBeUndefined();
  expect(
    toolchain?.volumes?.some((mount) => mount.includes("docker.sock"))
  ).toBe(false);
});

test("repo docs preview starts by default, bounded and routed without host ports", async () => {
  const docs = (await readComposeConfig()).services?.docs;

  expect(docs?.profiles).toBeUndefined();
  expect(docs?.command).toEqual(["bash", "/app/dev.sh"]);
  expect(docs?.build?.context).toBe("../site");
  expect(docs?.cpus).toBe(2);
  expect(docs?.mem_limit).toBe("6g");
  expect(docs?.ports).toBeUndefined();
  expect(docs?.privileged).toBeUndefined();
  expect(docs?.networks).toEqual(["hack-dev", "default"]);
  expect(docs?.labels).toEqual({
    caddy: "docs.hack-cli.hack.local",
    "caddy.reverse_proxy": "{{upstreams 3000}}",
    "caddy.tls": "internal",
  });
  expect(docs?.volumes).toEqual([
    "../package.json:/app/package.json:ro",
    "../docs:/app/docs:ro",
    "../scripts/docs:/app/scripts/docs:ro",
    "../site/app:/app/site/app:ro",
    "../site/components:/app/site/components:ro",
    "../site/lib:/app/site/lib:ro",
    "./docs/dev.sh:/app/dev.sh:ro",
    "docs_dependencies:/app/site/node_modules",
    "docs_build:/app/site/.next",
  ]);
});

test("repo docs preview mounts every file its site sources import from outside the site", async () => {
  const docs = (await readComposeConfig()).services?.docs;

  expect(
    await unresolvedDocsImports({
      composeDirectory: repoComposeDirectory,
      service: docs,
    })
  ).toEqual([]);
});

test("docs import check reports an unmounted file and a file outside the Turbopack root", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-docs-imports-"));
  try {
    const composeDirectory = join(root, ".hack");
    await mkdir(composeDirectory);
    await mkdir(join(root, "scripts/docs"), { recursive: true });
    await mkdir(join(root, "site/app"), { recursive: true });
    await writeFile(
      join(root, "package.json"),
      '{"workspaces":["packages/*"]}'
    );
    await writeFile(join(root, "scripts/docs/versions.json"), "{}");
    await writeFile(join(root, "site/app/local.ts"), "export const local = 1;");
    await writeFile(
      join(root, "site/app/page.tsx"),
      [
        'import manifest from "../../package.json";',
        'import versions from "../../scripts/docs/versions.json";',
        'import { local } from "./local";',
        "export default () => <p>{[manifest, versions, local].length}</p>;",
      ].join("\n")
    );
    await writeFile(
      join(root, "site/app/page.test.ts"),
      'import "../../host-only-fixture";'
    );
    const sources = [
      "../scripts/docs:/app/scripts/docs:ro",
      "../site/app:/app/site/app:ro",
      "docs_build:/app/site/.next",
    ];
    const manifestMount = "../package.json:/app/package.json:ro";
    const check = (volumes: readonly string[]) =>
      unresolvedDocsImports({
        composeDirectory,
        service: { build: { context: "../site" }, volumes },
      });

    expect(await check([manifestMount, ...sources])).toEqual([]);
    expect(await check(sources)).toEqual([
      "site/app/page.tsx imports ../../package.json: no docs volume provides /app/package.json",
      "site/app/page.tsx imports ../../scripts/docs/versions.json: /app/scripts/docs/versions.json is outside the Turbopack root /app/site",
    ]);

    // Mounted, but without `workspaces` Next keeps the root at the site.
    await writeFile(join(root, "package.json"), '{"name":"fixture"}');
    expect(await check([manifestMount, ...sources])).toEqual([
      "site/app/page.tsx imports ../../package.json: /app/package.json is outside the Turbopack root /app/site",
      "site/app/page.tsx imports ../../scripts/docs/versions.json: /app/scripts/docs/versions.json is outside the Turbopack root /app/site",
    ]);
  } finally {
    await rm(root, { force: true, recursive: true });
  }
});

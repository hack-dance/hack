import { mkdir, realpath, rm } from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { curateCliReference } from "./curate-cli";
import { embedDiagrams } from "./diagrams";
import { pinInstallerExamples } from "./installer-pin";
import {
  definitionLinkPattern,
  inlineLinkPattern,
  type LlmsPageEntry,
  maskInlineCodeSpans,
  renderLlmsIndex,
  renderMarkdownDocument,
  splitMarkdownBlocks,
  unmaskInlineCodeSpans,
} from "./llms";
import versions from "./versions.json";

let activeRevision = versions.v5.revision;
let activeFiles: readonly string[] = versions.v5.publicFiles;

export const repositoryRoot = resolve(import.meta.dir, "../..");
const canonicalDocsRoot = resolve(repositoryRoot, "docs");
const output = resolve(repositoryRoot, "site/content/docs");
const markdownOutput = resolve(repositoryRoot, "site/public/docs");
const heading = /^#\s+(.+)$/m;
const privatePath =
  /(?:^|\/)(?:_docs|\.hack-local|\.claude|\.codex|test-execution|node_modules|_internal|internal|evidence)(?:\/|$)/i;
const external = /^(?:[a-z][a-z\d+.-]*:|\/\/|#)/i;
const routes = new Map<string, string>();
const knownDocRoutes = new Set<string>(
  (["v4", "v5"] as const).flatMap((version) => {
    const manifest = versions[version];
    return [...manifest.entries, ...manifest.editorial].map(
      (page) =>
        `/docs/${version}${page.slug === "index" ? "" : `/${page.slug}`}`
    );
  })
);

/** Rename the old editorial label without corrupting source paths or identifiers. */
export function publishedTerminology(text: string): string {
  return text.replace(
    /(?<![\w/.#-])dogfooding(?![\w/-]|\.[a-z\d])/gi,
    "native runtime use"
  );
}

/** Reject invalid manifest paths before any source file is opened. */
export function resolvePublicSource(file: string): string {
  const source = resolve(repositoryRoot, file);
  const local = relative(canonicalDocsRoot, source);
  if (
    isAbsolute(local) ||
    local === "" ||
    local === ".." ||
    local.startsWith(`..${sep}`) ||
    !/^docs\/(?:[a-z\d][a-z\d-]*\/)*[a-z\d][a-z\d-]*\.md$/i.test(file) ||
    privatePath.test(file)
  ) {
    throw new Error(`Invalid public source: ${file}`);
  }
  return source;
}

function isKnownDocsPath(pathPart: string): boolean {
  const withoutTrailingSlash =
    pathPart.length > 1 ? pathPart.replace(/\/+$/, "") : pathPart;
  if (knownDocRoutes.has(withoutTrailingSlash)) {
    return true;
  }
  if (withoutTrailingSlash.endsWith(".md")) {
    return knownDocRoutes.has(withoutTrailingSlash.slice(0, -3));
  }
  return false;
}

/** Local links may point to staged docs or existing tracked public repository files. */
export function rewriteTarget(target: string, source: string): string {
  const suffixIndex = target.search(/[?#]/);
  const pathPart = suffixIndex < 0 ? target : target.slice(0, suffixIndex);
  const suffix = suffixIndex < 0 ? "" : target.slice(suffixIndex);

  if (/^\/(?:v4|v5)\/llms(?:-full)?\.txt$/.test(pathPart)) {
    return target;
  }
  if (isKnownDocsPath(pathPart)) {
    if (privatePath.test(decodeURIComponent(target))) {
      throw new Error(`Forbidden public link: ${target}`);
    }
    return target;
  }
  if (external.test(target)) {
    if (
      /^(?:javascript|data|file):/i.test(target) ||
      privatePath.test(decodeURIComponent(target))
    ) {
      throw new Error(`Forbidden external public link: ${target}`);
    }
    return target;
  }
  const absolute = resolve(dirname(source), decodeURIComponent(pathPart));
  const local = relative(repositoryRoot, absolute).split(sep).join("/");
  if (local.startsWith("../") || privatePath.test(local)) {
    throw new Error(
      `Forbidden public link: ${target} in ${relative(repositoryRoot, source)}`
    );
  }
  if (routes.has(absolute)) {
    return `${routes.get(absolute)}${suffix}`;
  }
  const isFile = activeFiles.includes(local);
  const isDirectory = activeFiles.some((path) => path.startsWith(`${local}/`));
  if (!(isFile || isDirectory)) {
    throw new Error(`Missing public source at pinned revision: ${local}`);
  }
  const encoded = local.split("/").map(encodeURIComponent).join("/");
  return `https://github.com/hack-dance/hack/${isFile ? "blob" : "tree"}/${activeRevision}/${encoded}${suffix}`;
}

function rewriteProseLinks(chunk: string, source: string): string {
  let rewritten = chunk;
  for (const pattern of [inlineLinkPattern, definitionLinkPattern]) {
    rewritten = rewritten.replace(
      pattern,
      (full, prefix: string, rawTarget: string, suffix: string) => {
        if (!rawTarget) {
          return full;
        }
        const isAngle = rawTarget.startsWith("<") && rawTarget.endsWith(">");
        const inner = isAngle ? rawTarget.slice(1, -1) : rawTarget;
        const replacement = rewriteTarget(inner, source);
        // Repository blob pages are navigable sources, not browser image assets.
        // Keep the source available without publishing a broken image embed.
        const publishedPrefix =
          prefix.startsWith("!") && external.test(replacement)
            ? `View image: ${prefix.slice(1)}`
            : prefix;
        const formattedTarget = isAngle ? `<${replacement}>` : replacement;
        return `${publishedPrefix}${formattedTarget}${suffix}`;
      }
    );
  }
  return rewritten;
}

/** Rewrite prose links outside fenced and inline code to canonical site or pinned GitHub routes. */
export function rewriteLinks(content: string, source: string): string {
  // Keep command/code examples byte-for-byte. Only prose links are navigational.
  return splitMarkdownBlocks(content)
    .map((block) => {
      if (block.fenced) {
        return block.text;
      }
      const { masked, codeSpans } = maskInlineCodeSpans(block.text);
      const rewritten = rewriteProseLinks(masked, source);
      return unmaskInlineCodeSpans(rewritten, codeSpans);
    })
    .join("\n");
}

async function writeOrCheck(
  path: string,
  text: string,
  check: boolean
): Promise<void> {
  if (check) {
    if ((await Bun.file(path).text()) !== text) {
      throw new Error(
        `Stale generated file: ${relative(repositoryRoot, path)}`
      );
    }
    return;
  }
  await mkdir(dirname(path), { recursive: true });
  await Bun.write(path, text);
}

async function writeDocuments(
  staged: Map<string, string>,
  check: boolean
): Promise<void> {
  if (check) {
    const existing = [
      ...new Bun.Glob("**/*").scanSync({ cwd: output, onlyFiles: true }),
    ].sort();
    if (
      JSON.stringify(existing) !== JSON.stringify([...staged.keys()].sort())
    ) {
      throw new Error("Staged corpus differs; run bun run docs:prepare");
    }
  } else {
    await rm(output, { recursive: true, force: true });
  }
  for (const [name, text] of staged) {
    await writeOrCheck(resolve(output, name), text, check);
  }
}

/** Reading order of the v5 "Native backend (beta)" section. */
const nativeSectionOrder = [
  "start",
  "overview",
  "try-it",
  "preflight",
  "setup",
  "log-follow",
  "limits",
  "install",
  "reference",
  "authored-commands",
  "config-import",
  "full-reference",
];
/** Keep recipes in reading order when snapshot and editorial sources are mixed. */
const recipeSectionOrder = [
  "overview",
  "cli-sign-in",
  "tunnels",
  "remote-database",
  "migrations",
  "environments",
  "deps-service",
  "dependency-directories",
  "cleanup",
  "config-examples",
  "common-pitfalls",
];
const sectionOrders: Record<string, readonly string[]> = {
  native: nativeSectionOrder,
  recipes: recipeSectionOrder,
};
const diagramsOutput = resolve(repositoryRoot, "site/public/diagrams");

/** Rendered diagrams are generated output: the directory holds exactly this run's set. */
async function writeDiagrams(
  diagrams: Map<string, string>,
  check: boolean
): Promise<void> {
  if (check) {
    const existing = [
      ...new Bun.Glob("*.svg").scanSync({
        cwd: diagramsOutput,
        onlyFiles: true,
      }),
    ].sort();
    if (
      JSON.stringify(existing) !== JSON.stringify([...diagrams.keys()].sort())
    ) {
      throw new Error("Rendered diagrams differ; run bun run docs:prepare");
    }
  } else {
    await rm(diagramsOutput, { recursive: true, force: true });
  }
  for (const [name, svg] of diagrams) {
    await writeOrCheck(resolve(diagramsOutput, name), svg, check);
  }
}

/** Per-page raw Markdown files are generated output under site/public/docs. */
async function writeMarkdownExports(
  markdownExports: Map<string, string>,
  check: boolean
): Promise<void> {
  if (check) {
    let existing: string[];
    try {
      existing = [
        ...new Bun.Glob("**/*").scanSync({
          cwd: markdownOutput,
          onlyFiles: true,
        }),
      ].sort();
    } catch {
      throw new Error("Raw Markdown docs missing; run bun run docs:prepare");
    }
    if (
      JSON.stringify(existing) !==
      JSON.stringify([...markdownExports.keys()].sort())
    ) {
      throw new Error("Raw Markdown docs differ; run bun run docs:prepare");
    }
  } else {
    await rm(markdownOutput, { recursive: true, force: true });
  }
  for (const [name, text] of markdownExports) {
    await writeOrCheck(resolve(markdownOutput, name), text, check);
  }
}

function documentRoute(version: string, slug: string): string {
  return `/docs/${version}${slug === "index" ? "" : `/${slug}`}`;
}

interface EditorialSource {
  readonly slug?: string;
  readonly title?: string;
  readonly sourceRevision?: string;
  readonly sourceLabel?: string;
  readonly sourceFile?: string;
}

/** An explicit editorial source labels one page, never the runtime corpus. */
export function resolveEditorialSource(
  page: EditorialSource,
  defaults: { readonly revision: string; readonly label: string }
): { revision: string; label: string; file: string; explicit: boolean } {
  const { sourceRevision, sourceLabel, sourceFile } = page;
  if (
    sourceRevision === undefined &&
    sourceLabel === undefined &&
    sourceFile === undefined
  ) {
    return { ...defaults, file: "README.md", explicit: false };
  }
  if (
    typeof sourceRevision !== "string" ||
    !/^[a-f0-9]{40}$/.test(sourceRevision) ||
    typeof sourceLabel !== "string" ||
    !/^[A-Za-z0-9][A-Za-z0-9 .()-]{0,119}$/.test(sourceLabel) ||
    typeof sourceFile !== "string"
  ) {
    throw new Error("Invalid editorial source provenance");
  }
  resolvePublicSource(sourceFile);
  return {
    revision: sourceRevision,
    label: sourceLabel,
    file: sourceFile,
    explicit: true,
  };
}

async function readSnapshot(
  file: string,
  expectedHash?: string
): Promise<string> {
  const path = resolvePublicSource(file);
  if ((await realpath(path)) !== path) {
    throw new Error(`Snapshot follows symlink: ${file}`);
  }
  const raw = await Bun.file(path).text();
  if (
    expectedHash !== undefined &&
    new Bun.CryptoHasher("sha256").update(raw).digest("hex") !== expectedHash
  ) {
    throw new Error(`Source snapshot changed: ${file}`);
  }
  return raw;
}

/**
 * A snapshot is taken at the release commit, before that release's tag exists,
 * so its installer artifacts and shell version variable can still name the
 * previous prerelease. Published examples use the corpus's pinned release.
 */
export function pinnedBootstrapText(text: string, label: string): string {
  const prerelease = /next\.(\d+)/.exec(label)?.[1];
  return prerelease
    ? pinInstallerExamples({ text, tag: `v5.0.0-next.${prerelease}` })
    : text;
}

function publishedCliText(text: string, version: "v4" | "v5"): string {
  let curated = curateCliReference(text, { version });
  if (version === "v5") {
    curated = curated.replace(
      "# hack CLI reference",
      `# hack CLI reference\n\nThis reference omits the retired agent instruction-management commands (\`hack setup sync\`, standalone \`hack setup\` exports and \`hack agent prime\`), which refuse in v5. See [Agent integrations](${documentRoute(version, "integrations")}) for the opt-in plugin and MCP setup.`
    );
  }
  return curated.replace(
    "commands with `--json` emit a `{ok, data, error}` envelope on stdout.",
    `JSON shapes vary by command and backend. See [Command and output contracts](${documentRoute(version, "reference/command-contracts")}) for envelopes, bare reports and streamed records.`
  );
}

function editorialProvenanceLabel(source: {
  explicit: boolean;
  label: string;
}): string {
  return source.explicit ? `; source label: ${source.label}` : "";
}

/** Site discovery links supplement the hashed environment guide across pins. */
function recipeLinksForPage(
  version: "v4" | "v5",
  slug: string
): { markdown: string; provenance: string } {
  if (version !== "v5" || slug !== "env") {
    return { markdown: "", provenance: "" };
  }
  return {
    markdown: `\n\n## Copy-paste recipes\n\nStart with [Environments](${documentRoute(version, "recipes/environments")}) for overlays,\n[Remote database](${documentRoute(version, "recipes/remote-database")}) for service and host scopes,\nor [Config examples](${documentRoute(version, "recipes/config-examples")}) for complete project files.\n`,
    provenance: "; site recipe links appended",
  };
}

/** Write the sidebar order of each folder that has pages in this version. */
function stageFolderNavigation(
  version: string,
  pageSlugs: readonly string[],
  staged: Map<string, string>
): void {
  for (const [folder, title] of [
    ["guides", "Guides"],
    ["recipes", "Recipes"],
    ["reference", "Reference"],
    ["native", "Native backend (beta)"],
  ] as const) {
    const slugs = pageSlugs
      .filter((slug) => slug.startsWith(`${folder}/`))
      .map((slug) => slug.slice(folder.length + 1));
    if (slugs.length === 0) {
      continue;
    }
    const order = sectionOrders[folder] ?? [];
    staged.set(
      `${version}/${folder}/meta.json`,
      JSON.stringify({
        title,
        pages: [
          ...order.filter((slug) => slugs.includes(slug)),
          ...slugs.filter((slug) => !order.includes(slug)),
        ],
      })
    );
  }
}

async function stageVersion(
  version: "v4" | "v5",
  staged: Map<string, string>,
  exports: Map<string, string>,
  markdownExports: Map<string, string>,
  diagrams: Map<string, string>
): Promise<void> {
  const manifest = versions[version];
  activeRevision = manifest.revision;
  activeFiles = manifest.publicFiles;
  routes.clear();
  for (const entry of manifest.entries) {
    // Editorial replacement must not weaken the preserved-original hash gate.
    await readSnapshot(entry.snapshot, entry.sha256);
    routes.set(
      resolvePublicSource(entry.file),
      documentRoute(version, entry.slug)
    );
    // Editorial links address site slugs even after a snapshot replaces a fork.
    routes.set(
      resolvePublicSource(`docs/site/${entry.slug}.md`),
      documentRoute(version, entry.slug)
    );
  }
  for (const { slug } of manifest.editorial) {
    routes.set(
      resolvePublicSource(`docs/site/${slug}.md`),
      documentRoute(version, slug)
    );
  }
  const llmsPages: LlmsPageEntry[] = [];
  const corpus: string[] = [];
  const entries = manifest.entries.filter(
    (entry) => !manifest.editorial.some((page) => page.slug === entry.slug)
  );
  const pages = [
    ...entries.map((entry) => ({
      ...entry,
      editorial: false,
      source: {
        revision: manifest.revision,
        label: manifest.label,
        file: entry.file,
        explicit: false,
      },
    })),
    ...manifest.editorial.map((page) => ({
      file: `docs/site/${page.slug}.md`,
      slug: page.slug,
      title: page.title,
      snapshot: `docs/versions/${version}/${page.slug}.md`,
      sha256: "",
      editorial: true,
      source: resolveEditorialSource(page, manifest),
    })),
  ];
  for (const entry of pages) {
    const raw = await readSnapshot(
      entry.snapshot,
      entry.editorial ? undefined : entry.sha256
    );
    let text = publishedTerminology(
      await rewriteLinks(raw, resolvePublicSource(entry.file))
    );
    if (entry.slug === "reference/cli") {
      text = publishedCliText(text, version);
    }
    text = pinnedBootstrapText(text, manifest.label);
    const additions = recipeLinksForPage(version, entry.slug);
    text += additions.markdown;
    const url = `https://hack.foo/docs/${version}${entry.slug === "index" ? "" : `/${entry.slug}`}`;
    const provenance = entry.editorial
      ? `Editorial source: ${entry.snapshot}; based on ${entry.source.revision}${editorialProvenanceLabel(entry.source)}`
      : `Original: ${entry.file}; revision: ${manifest.revision}; SHA-256: ${entry.sha256}${additions.provenance}`;
    const page = await embedDiagrams(
      text.replace(heading, "").trim(),
      diagrams,
      `${version}/${entry.slug}`
    );
    staged.set(
      `${version}/${entry.slug}.md`,
      `---\ntitle: ${JSON.stringify(entry.title)}\n---\n\n${page}\n\n---\n\nSource: [${entry.source.label} · ${entry.source.explicit ? entry.source.file : entry.file}](https://github.com/hack-dance/hack/blob/${entry.source.revision}/${entry.source.file}).\n`
    );
    markdownExports.set(
      `${version}${entry.slug === "index" ? "" : `/${entry.slug}`}.md`,
      renderMarkdownDocument({
        title: entry.title,
        file: entry.file,
        text,
        source: entry.source,
      })
    );
    llmsPages.push({ slug: entry.slug, title: entry.title, text });
    corpus.push(`<!-- ${provenance}; URL: ${url} -->\n${text}`);
  }
  // Pages only some versions publish appear in the sidebar only where they exist.
  const optional = (slug: string): string[] =>
    pages.some((entry) => entry.slug === slug) ? [slug] : [];
  staged.set(
    `${version}/meta.json`,
    JSON.stringify({
      title: manifest.label,
      pages: [
        "index",
        "install",
        "getting-started",
        "upgrade",
        ...optional("native/start"),
        ...optional("troubleshooting"),
        ...optional("release-notes"),
        "core",
        "env",
        "lifecycle",
        "sessions",
        ...optional("dev"),
        "agent-handoff",
        "guides",
        ...(pages.some((entry) => entry.slug.startsWith("recipes/"))
          ? ["recipes"]
          : []),
        "integrations",
        ...(pages.some((entry) => entry.slug.startsWith("native/"))
          ? ["native"]
          : []),
        "cli",
        "architecture",
        "reference",
      ],
    })
  );
  stageFolderNavigation(
    version,
    pages.map((entry) => entry.slug),
    staged
  );
  exports.set(
    `${version}/llms.txt`,
    renderLlmsIndex({
      version,
      label: manifest.label,
      revision: manifest.revision,
      pages: llmsPages,
    })
  );
  exports.set(`${version}/llms-full.txt`, `${corpus.join("\n\n---\n\n")}\n`);
}

export async function prepare(check = false): Promise<void> {
  const staged = new Map<string, string>();
  const exports = new Map<string, string>();
  const markdownExports = new Map<string, string>();
  const diagrams = new Map<string, string>();
  for (const version of ["v5", "v4"] as const) {
    await stageVersion(version, staged, exports, markdownExports, diagrams);
  }
  await writeDiagrams(diagrams, check);
  staged.set("meta.json", JSON.stringify({ pages: ["v5", "v4"] }));
  await writeDocuments(staged, check);
  await writeMarkdownExports(markdownExports, check);
  for (const [name, text] of exports) {
    await writeOrCheck(
      resolve(repositoryRoot, "site/public", name),
      text,
      check
    );
  }
  for (const name of ["llms.txt", "llms-full.txt"]) {
    await writeOrCheck(
      resolve(repositoryRoot, "site/public", name),
      exports.get(`v5/${name}`) ?? "",
      check
    );
  }
  console.log(
    `${check ? "Checked" : "Staged"} versioned allowlisted public documents, raw Markdown twins, navigation and LLM corpus.`
  );
}
if (import.meta.main) {
  await prepare();
}

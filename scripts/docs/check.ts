import { resolve } from "node:path";
import { agentCompatibilityCommands, curateCliReference } from "./curate-cli";
import { assertPinnedInstallers } from "./installer-pin";
import {
  type DocsVersion,
  documentMarkdownRoute,
  documentMarkdownUrl,
  extractBacktickCodeTokens,
  extractHackFooUrls,
  extractLeadingMarkdownH1,
  extractMarkdownHeadingSlugs,
  extractMarkdownLinkTargets,
  extractMarkdownProse,
  getCuratedLlmsDescription,
  type MarkdownProseExtract,
  type MarkdownTableRow,
  normalizeMarkdownTitle,
  renderMarkdownDocument,
  rewriteMarkdownExportLinks,
  rewriteMarkdownExportTarget,
  stripLeadingMarkdownH1,
} from "./llms";
import {
  pinnedBootstrapText,
  prepare,
  publishedTerminology,
  repositoryRoot,
  resolveEditorialSource,
  resolvePublicSource,
  rewriteLinks,
  rewriteTarget,
} from "./prepare";
import { readmeDiagrams } from "./readme-diagrams";
import { isVersionedSearchUrl } from "./version-boundary";
import versions from "./versions.json";

await readmeDiagrams({ check: true });
await prepare(true);
// Prose labels are normalized; source citations and filenames retain their bytes.
for (const [input, expected] of [
  ["Dogfooding.", "native runtime use."],
  ["Dogfooding guide", "native runtime use guide"],
  ["docs/guides/v5-dogfooding.md", "docs/guides/v5-dogfooding.md"],
  ["dogfooding.md", "dogfooding.md"],
  ["#dogfooding", "#dogfooding"],
] as const) {
  if (publishedTerminology(input) !== expected) {
    throw new Error(`Editorial terminology boundary failed: ${input}`);
  }
}
// Boundary checks: traversal, private evidence, untracked input must never become a link.
const source = resolve(repositoryRoot, "docs/README.md");
for (const target of [
  "../../outside.md",
  "../_docs/private.md",
  "../_internal/native-evidence.md",
  "https://example.com/%5Fdocs/private.md",
  "javascript:alert(1)",
  "../.hack-local/evidence.md",
  "../test-execution/log.md",
  "missing-public-document.md",
  "../example",
  "../examples/not-a-tracked-directory",
  "site/not-a-manifest-page.md",
]) {
  let rejected = false;
  try {
    await rewriteTarget(target, source);
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error(`Public boundary accepted ${target}`);
  }
}
if (
  (await rewriteTarget("core.md#commands", source)) !== "/docs/v4/core#commands"
) {
  throw new Error("Canonical doc links must use site routes");
}
console.log("Public link boundaries and canonical route rewriting passed.");

if (
  (await rewriteTarget("../examples", source)) !==
  `https://github.com/hack-dance/hack/tree/${versions.v4.revision}/examples`
) {
  throw new Error("Tracked directory links must use pinned repository trees");
}
console.log("Tracked directory links and untracked-prefix refusals passed.");
if (
  (await rewriteTarget(
    "reference/cli.md",
    resolve(repositoryRoot, "docs/site/index.md")
  )) !== "/docs/v4/reference/cli"
) {
  throw new Error("Editorial links must survive replacement by snapshots");
}

// Manifest inputs are independently validated before realpath/Bun.file can read them.
for (const file of [
  "docs/../../outside.md",
  "docs/../README.md",
  "/tmp/outside.md",
  "../docs/core.md",
  "docs/_internal/native-evidence.md",
  "docs/core.ts",
  "docs/../docs/core.md",
  "docs\\..\\outside.md",
]) {
  let rejected = false;
  try {
    resolvePublicSource(file);
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error(`Manifest boundary accepted ${file}`);
  }
}
if (
  resolvePublicSource("docs/core.md") !==
  resolve(repositoryRoot, "docs/core.md")
) {
  throw new Error("Canonical Markdown source rejected");
}
console.log(
  "Manifest source containment and Markdown schema boundaries passed."
);

// Inline diagrams must be served assets. Remote repository pages remain links.
for (const page of new Bun.Glob("**/*.md").scanSync({
  cwd: resolve(repositoryRoot, "site/content/docs"),
})) {
  const text = await Bun.file(
    resolve(repositoryRoot, "site/content/docs", page)
  ).text();
  if (/!\[[^\]\n]*\]\(\s*(?:https?:)?\/\//i.test(text)) {
    throw new Error(`Remote image embed in published page: ${page}`);
  }
}
for (const [page, image] of [
  ["native/authored-commands", "docs/native/log-follow.svg"],
  ["native/full-reference", "docs/diagrams/native-setup.svg"],
  ["native/full-reference", "docs/reference/native-publisher-stop.svg"],
] as const) {
  const text = await Bun.file(
    resolve(repositoryRoot, `site/content/docs/v5/${page}.md`)
  ).text();
  const target = `https://github.com/hack-dance/hack/blob/${versions.v5.revision}/${image}`;
  if (!text.includes(`](${target})`)) {
    throw new Error(`Pinned source image link lost: ${page}/${image}`);
  }
}

for (const version of ["v4", "v5"]) {
  const cli = await Bun.file(
    resolve(repositoryRoot, `site/content/docs/${version}/reference/cli.md`)
  ).text();
  if (
    /^## `hack (gateway|node|remote|dispatch|internal|the|ssh|x)(?:\s|`)/m.test(
      cli
    ) ||
    /^## (Beta|Experimental \(unsupported\)|Internal|Fun|Extensions)$/m.test(
      cli
    )
  ) {
    throw new Error(`Excluded CLI surface published: ${version}`);
  }
  for (const section of [
    "## `hack logs ",
    "## `hack env list`",
    version === "v4" ? "## `hack setup sync`" : "## `hack setup tmux`",
    "## `hack branch`",
  ]) {
    if (!cli.includes(section)) {
      throw new Error(`Public CLI section lost: ${version}/${section}`);
    }
  }
  const corpus = await Bun.file(
    resolve(repositoryRoot, `site/public/${version}/llms-full.txt`)
  ).text();
  const other = version === "v4" ? "v5" : "v4";
  if (
    corpus.includes(`https://hack.foo/docs/${other}/`) ||
    publishedTerminology(corpus) !== corpus
  ) {
    throw new Error(`Mixed or obsolete public corpus: ${version}`);
  }
  const index = await Bun.file(
    resolve(repositoryRoot, `site/public/${version}/llms.txt`)
  ).text();
  for (const route of ["install", "getting-started", "agent-handoff"]) {
    if (!index.includes(`/docs/${version}/${route}`)) {
      throw new Error(`Missing entry point: ${version}/${route}`);
    }
  }
}
if (
  (await Bun.file(resolve(repositoryRoot, "site/public/llms.txt")).text()) !==
  (await Bun.file(resolve(repositoryRoot, "site/public/v5/llms.txt")).text())
) {
  throw new Error("Default agent index must select v5");
}
console.log(
  "Version-isolated exports, entry points and default version passed."
);

/** Retired agent automation must never be published as a runnable v5 recipe. */
const retiredAutomation =
  /(?:^|[\s`"'|])(?:[^\s`"'|]*\/)?hack(?:-cli|-next|-v5)?["']?\s+(?:agent prime|setup (?:cursor|claude|codex|agents|sync))(?=[\s`]|$)/m;

function fencedBlocks(text: string): string[] {
  return [...text.matchAll(/^(```|~~~)[^\n]*\n([\s\S]*?)\n\1/gm)].map(
    (match) => match[2] ?? ""
  );
}

function assertExplicitAgentContent(text: string): void {
  if (
    /--(?:docs|agents-md|claude-md|install-missing)(?:[\s=`]|$)/m.test(text)
  ) {
    throw new Error("Instruction-write flag promoted");
  }
  if (/### SetupSync|^\| `SetupSync/m.test(text)) {
    throw new Error("Retired setup-sync report promoted");
  }
  for (const block of fencedBlocks(text)) {
    if (retiredAutomation.test(block)) {
      throw new Error("Retired agent automation published as a recipe");
    }
  }
}

const v5Root = resolve(repositoryRoot, "site/content/docs/v5");
for (const file of new Bun.Glob("**/*.md").scanSync({ cwd: v5Root })) {
  assertExplicitAgentContent(await Bun.file(resolve(v5Root, file)).text());
}
for (const file of [
  "site/public/v5/llms-full.txt",
  "site/public/llms-full.txt",
]) {
  assertExplicitAgentContent(
    await Bun.file(resolve(repositoryRoot, file)).text()
  );
}
const integrations = await Bun.file(resolve(v5Root, "integrations.md")).text();
for (const fact of [
  "codex plugin marketplace add hack-dance/hack",
  "claude plugin install hack@hack-dance",
  "hack-mcp",
  "hack mcp serve",
  "retired automatic instruction injection",
]) {
  if (!integrations.includes(fact)) {
    throw new Error(`Agent interface fact lost: ${fact}`);
  }
}
for (const skill of [
  "hack-cli",
  "hack-branches",
  "hack-env",
  "hack-diagnose",
  "hack-config",
  "hack-native",
  "hack-init",
  "hack-install",
  "hack-remote",
  "hack-feedback",
]) {
  if (!integrations.includes(`| ${skill} |`)) {
    throw new Error(`Shipped skill missing: ${skill}`);
  }
}

// Positive and negative controls for the guard and editorial provenance.
assertExplicitAgentContent(
  "In v5, `hack setup sync` and `hack agent prime` refuse with a retirement notice."
);
assertExplicitAgentContent(
  "```sh\nhack init --with codex\nhack agent onboard\n```"
);
for (const bad of [
  "```sh\nhack setup sync --all-scopes\n```",
  "```sh\nhack agent prime --check\n```",
  '~~~sh\n"$HOME/.hack-next/bin/hack-next" setup codex\n~~~',
  "| `--agents-md` | Write repository guidance |",
  "### SetupSyncTargetResult",
]) {
  let rejected = false;
  try {
    assertExplicitAgentContent(bad);
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error(`Agent curation accepted a retired fixture: ${bad}`);
  }
}
const sampleSource = versions.v5.editorial.find(
  (page) => "sourceRevision" in page
);
if (!(sampleSource && "sourceRevision" in sampleSource)) {
  throw new Error("Expected at least one explicitly sourced editorial page");
}
const sourceDefaults = {
  revision: versions.v5.revision,
  label: versions.v5.label,
};
resolveEditorialSource(sampleSource, sourceDefaults);
for (const invalid of [
  { sourceRevision: "bad", sourceLabel: "x", sourceFile: "docs/core.md" },
  { sourceRevision: versions.v5.revision },
  {
    sourceRevision: versions.v5.revision,
    sourceLabel: "x",
    sourceFile: "docs/../private.md",
  },
]) {
  let rejected = false;
  try {
    resolveEditorialSource(invalid, sourceDefaults);
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error("Invalid editorial provenance accepted");
  }
}

/** One upgrade guide: the stable path, with the assistant, migration and rollback. */
const upgradeGuide = await Bun.file(resolve(v5Root, "upgrade.md")).text();
for (const fact of [
  "brew upgrade hack-dance/tap/hack",
  "hack upgrade check",
  "hack upgrade snapshot",
  "hack env migrate --apply",
  "hack upgrade rollback --rollback-manifest",
]) {
  if (!upgradeGuide.includes(fact)) {
    throw new Error(`Upgrade guide contract missing: ${fact}`);
  }
}
const guideNavigation: unknown = JSON.parse(
  await Bun.file(resolve(v5Root, "guides/meta.json")).text()
);
if (
  !(
    typeof guideNavigation === "object" &&
    guideNavigation !== null &&
    "pages" in guideNavigation &&
    Array.isArray(guideNavigation.pages) &&
    guideNavigation.pages.includes("breaking-changes") &&
    !guideNavigation.pages.includes("upgrade-from-v4")
  )
) {
  throw new Error(
    "Guide navigation must list breaking changes and no second upgrade guide"
  );
}

/** v5 explains the Compose examples and the native engine selection. */
for (const [file, facts] of [
  ["getting-started.md", ["hack up --detach", "Compose", "native"]],
  ["core.md", ["Compose backend", "native backend", "runtime.engine"]],
  ["upgrade.md", ["Compose", "native", "Retired", "Hack Tickets", "dashboard"]],
  [
    "install.md",
    [
      "brew install hack-dance/tap/hack",
      "releases/latest/download/hack-install.sh",
      "Turn on the native engine (preview)",
      "hack config set runtime.engine native",
      "HACK_RUNTIME_BACKEND=compose",
      "hack global install",
    ],
  ],
] as const) {
  const text = await Bun.file(resolve(v5Root, file)).text();
  for (const fact of facts) {
    if (!text.includes(fact)) {
      throw new Error(`v5 framing fact missing: ${file}/${fact}`);
    }
  }
}
// Exercise both publication branches against identical synthetic source sections.
for (const command of agentCompatibilityCommands) {
  const fixture = `## \`hack ${command}\`\n\nPinned compatibility body\n\n## \`hack logs [service]\`\n\nRuntime logs\n`;
  if (
    !curateCliReference(fixture, { version: "v4" }).includes(command) ||
    curateCliReference(fixture, { version: "v5" }).includes(command) ||
    !curateCliReference(fixture, { version: "v5" }).includes("Runtime logs")
  ) {
    throw new Error(
      `Version-specific agent command curation failed: ${command}`
    );
  }
}
console.log("Explicit-agent publication and v5 framing controls passed.");

for (const version of ["v4", "v5"] as const) {
  const other = version === "v4" ? "v5" : "v4";
  for (const url of [
    `/docs/${version}`,
    `/docs/${version}#setup`,
    `/docs/${version}/install`,
    `/docs/${version}/env#keys`,
  ]) {
    if (!isVersionedSearchUrl(url, version)) {
      throw new Error(`Rejected valid search URL: ${url}`);
    }
  }
  for (const url of [
    `/docs/${other}`,
    `/docs/${other}/install`,
    `/docs/${version}0`,
    `/docs/${version}-other`,
    `/docs/${version}/../${other}/env`,
    `//example.com/docs/${version}`,
    `/\\example.com/docs/${version}`,
    `https://example.com/docs/${version}`,
    null,
  ]) {
    if (isVersionedSearchUrl(url, version)) {
      throw new Error(`Accepted escaping search URL: ${url}`);
    }
  }
}
console.log(
  "Search index/anchor acceptance and cross-version negative controls passed."
);

// The install page must point at the pinned prerelease's shell bootstrap.
const prerelease = /next\.(\d+)/.exec(versions.v5.label)?.[1];
if (!prerelease) {
  throw new Error(
    "v5 label must name the pinned prerelease, e.g. v5 (next.12)"
  );
}
// Installer artifacts and version variables must all select the release pin.
const stagedV5 = resolve(repositoryRoot, "site/content/docs/v5");
const installerTag = `v5.0.0-next.${prerelease}`;
// A link whose text wraps a line must still be rewritten: a relative Markdown
// target left at the start of a staged line would 404 on the site.
const unrewrittenWrappedLink =
  /^[^[\]\n]*\]\((?![a-z][a-z\d+.-]*:|\/|#)[^)\s]*\.md/m;
for (const file of new Bun.Glob("**/*.md").scanSync({ cwd: stagedV5 })) {
  const staged = (await Bun.file(resolve(stagedV5, file)).text()).replace(
    /^\s*(```|~~~)[\s\S]*?^\s*\1.*$/gm,
    ""
  );
  if (unrewrittenWrappedLink.test(staged)) {
    throw new Error(`Unrewritten wrapped link in published v5 page ${file}`);
  }
}
for (const file of new Bun.Glob("**/*.md").scanSync({ cwd: stagedV5 })) {
  assertPinnedInstallers({
    text: await Bun.file(resolve(stagedV5, file)).text(),
    tag: installerTag,
    source: `Published v5 page ${file}`,
  });
}
// The live install examples must name the same prerelease, so the repository
// docs and the site never tell a reader to install different versions.
// The `V=5.0.0-next.N` shell variable used by install and setup examples.
const liveDocs = resolve(repositoryRoot, "docs");
for (const file of new Bun.Glob("**/*.md").scanSync({ cwd: liveDocs })) {
  if (file.startsWith("versions/")) {
    continue;
  }
  assertPinnedInstallers({
    text: await Bun.file(resolve(liveDocs, file)).text(),
    tag: installerTag,
    source: `docs/${file}`,
  });
}
for (const text of [
  "releases/download/v5.0.0-next.1/hack-next-install.sh",
  "releases/download/v4.2.4/hack-next-install.sh?download=1",
  "releases/download/unexpected/hack-next-manager-darwin-arm64)",
  "releases/download/v5.0.0-next.1/INSTALLER-SHA256SUMS",
  "V=5.0.0-next.1 # installed version",
]) {
  let rejected = false;
  try {
    assertPinnedInstallers({
      text,
      tag: installerTag,
      source: "negative control",
    });
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error(`Stale installer control accepted: ${text}`);
  }
}

if (
  pinnedBootstrapText(
    "releases/download/v5.0.0-next.1/hack-next-install.sh",
    `v5 (next.${prerelease})`
  ) !== `releases/download/v5.0.0-next.${prerelease}/hack-next-install.sh` ||
  pinnedBootstrapText(
    "releases/download/v5.0.0-next.1/other.sh",
    "v5 (next.9)"
  ) !== "releases/download/v5.0.0-next.1/other.sh"
) {
  throw new Error("Bootstrap pinning control failed");
}
for (const artifact of [
  "hack-next-install.sh",
  "hack-next-manager-darwin-arm64",
  "INSTALLER-SHA256SUMS",
]) {
  for (const suffix of [
    "",
    ")",
    "?download=1",
    "#checksum",
    "<",
    "&download",
  ]) {
    const input = `releases/download/v5.0.0-next.1/${artifact}${suffix}`;
    const rewritten = pinnedBootstrapText(input, versions.v5.label);
    if (
      rewritten !== `releases/download/${installerTag}/${artifact}${suffix}`
    ) {
      throw new Error(`Installer artifact pinning failed: ${input}`);
    }
    assertPinnedInstallers({
      text: rewritten,
      tag: installerTag,
      source: input,
    });
  }
}
if (
  pinnedBootstrapText(
    "V=5.0.0-next.1 # installed version",
    `v5 (next.${prerelease})`
  ) !== `V=5.0.0-next.${prerelease} # installed version`
) {
  throw new Error("Installer version-variable pinning failed");
}
const install = await Bun.file(resolve(v5Root, "install.md")).text();
const bootstrapUrl = `https://github.com/hack-dance/hack/releases/download/v5.0.0-next.${prerelease}/hack-next-install.sh`;
const candidateInstall = await Bun.file(
  resolve(repositoryRoot, "docs/guides/candidate-install.md")
).text();
for (const fact of [bootstrapUrl, "sh hack-next-install.sh"]) {
  if (!candidateInstall.includes(fact)) {
    throw new Error(`Prerelease installation boundary missing: ${fact}`);
  }
}
if (install.includes("hack-next-install.sh")) {
  throw new Error(
    "Stable installation must not require the prerelease bootstrap"
  );
}
if (
  new RegExp(`releases/download/v5\\.0\\.0-next\\.(?!${prerelease}/)`).test(
    candidateInstall
  )
) {
  throw new Error(
    "Candidate install guide names a different prerelease than the pin"
  );
}
const navigation = await Bun.file(resolve(v5Root, "meta.json")).json();
if (navigation.title !== versions.v5.label) {
  throw new Error("Stale v5 navigation label");
}
const recipeNavigation = await Bun.file(
  resolve(v5Root, "recipes/meta.json")
).json();
const nativeNavigation = await Bun.file(
  resolve(v5Root, "native/meta.json")
).json();
const nativePreflightIndex = nativeNavigation.pages.indexOf("preflight");
if (
  nativePreflightIndex < 1 ||
  nativeNavigation.pages[nativePreflightIndex - 1] !== "try-it"
) {
  throw new Error("Native preflight must follow Try it in navigation");
}
for (const [file, facts] of [
  ["architecture.md", ["proxy network", "proxy_network", "hack global up"]],
  ["reference/cli.md", ["--native-preflight"]],
  ["native/preflight.md", ["runtime_review.status", "ready: false"]],
  ["guides/proxy-network-repair.md", ["hack global up", "ok: null"]],
  ["native/setup.md", ["under verification", "runtime setup", "next.16"]],
  [
    "native/log-follow.md",
    ["under verification", "--follow", "native_log_stopped_idle"],
  ],
] as const) {
  const text = await Bun.file(resolve(v5Root, file)).text();
  for (const fact of facts) {
    if (!text.includes(fact)) {
      throw new Error(`Pinned release feature missing: ${file}/${fact}`);
    }
  }
}
if (
  JSON.stringify(recipeNavigation.pages) !==
  JSON.stringify([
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
  ])
) {
  throw new Error(
    "Recipe navigation must keep its reading order across source types"
  );
}
for (const file of ["site/public/llms.txt", "site/public/v5/llms.txt"]) {
  const text = await Bun.file(resolve(repositoryRoot, file)).text();
  if (!text.includes(versions.v5.revision)) {
    throw new Error(`Stale v5 release provenance: ${file}`);
  }
}
console.log(
  "Pinned installer, navigation and release-export contracts passed."
);

// A guide present at the release pin still needs an explicit publication entry.
for (const slug of ["linux-setup", "linux-certificate-trust"]) {
  const entry = versions.v5.entries.find(
    (page) => page.slug === `guides/${slug}`
  );
  if (!(entry && guideNavigation.pages.includes(slug))) {
    throw new Error(
      `Linux guide missing from publication or navigation: ${slug}`
    );
  }
  const guide = await Bun.file(resolve(v5Root, `guides/${slug}.md`)).text();
  if (
    !guide.includes(
      `https://github.com/hack-dance/hack/blob/${versions.v5.revision}/${entry.file}`
    )
  ) {
    throw new Error(`Linux guide lost pinned source footer: ${slug}`);
  }
  for (const file of [
    "index.md",
    "install.md",
    "reference/configuration-fields.md",
  ]) {
    const text = await Bun.file(resolve(v5Root, file)).text();
    if (!text.includes(`](/docs/v5/guides/${slug})`)) {
      throw new Error(`Linux guide discovery link missing: ${file}/${slug}`);
    }
  }
}
console.log("Linux guide publication, discovery and provenance passed.");

function assertNoObsoleteInstallRecipe(text: string): void {
  if (
    /(?:python3?\s+[^\n]*(?:install-prerelease\.py|hack-next-install\.py|manager\.py)|--version\s+5\.0\.0-next\.1(?:\s|$))/m.test(
      text
    )
  ) {
    throw new Error("Obsolete Python/next.1 installation recipe promoted");
  }
}
for (const text of [
  "python3 hack-next-install.py install --version 5.0.0-next.1",
  'python3 "$HOME/.hack-next/manager.py" status',
  "sh hack-next-install.sh --version 5.0.0-next.1",
]) {
  let rejected = false;
  try {
    assertNoObsoleteInstallRecipe(text);
  } catch {
    rejected = true;
  }
  if (!rejected) {
    throw new Error("Obsolete installer negative control was accepted");
  }
}
assertNoObsoleteInstallRecipe(
  "The next.1 Python recipe is historical; use the shell bootstrap."
);
for (const file of [
  "site/public/v5/llms-full.txt",
  "site/public/llms-full.txt",
]) {
  assertNoObsoleteInstallRecipe(
    await Bun.file(resolve(repositoryRoot, file)).text()
  );
}
console.log("Python/next.1 recipe negative controls and full exports passed.");

// Raw Markdown export link rewriting: end-to-end across both prepare.ts and
// llms.ts passes, covering query strings, relative source links with queries,
// angle-bracket destinations, autolinks, multiline destinations, single/multiline
// inline code spans, top-level and blockquoted code fences, and wrapped links.
for (const [input, expected] of [
  ["/docs/v5", "https://hack.foo/docs/v5.md"],
  ["/docs/v5/core#commands", "https://hack.foo/docs/v5/core.md#commands"],
  [
    "/docs/v5/install?source=agent#setup",
    "https://hack.foo/docs/v5/install.md?source=agent#setup",
  ],
  [
    "https://hack.foo/docs/v5/native/start#prepare-the-runtime",
    "https://hack.foo/docs/v5/native/start.md#prepare-the-runtime",
  ],
  ["/docs/v5/install.md", "https://hack.foo/docs/v5/install.md"],
  ["/v5/llms.txt", "https://hack.foo/v5/llms.txt"],
  ["/v5/llms-full.txt", "https://hack.foo/v5/llms-full.txt"],
  ["https://github.com/hack-dance/hack", "https://github.com/hack-dance/hack"],
  ["#local-section", "#local-section"],
] as const) {
  if (rewriteMarkdownExportTarget(input) !== expected) {
    throw new Error(`Markdown export link rewrite failed: ${input}`);
  }
}
const linkRewriteFixture = [
  "See [Install](/docs/v5/install), [`hack up`](/docs/v5/getting-started),",
  "[Docs root md](/docs/v5.md?source=agent),",
  "[Install md](/docs/v5/install.md?source=agent),",
  "[Install md slash](/docs/v5/install.md/?source=agent),",
  "[Install slash](/docs/v5/install/#setup),",
  "[core query](core.md?source=agent#commands),",
  "[angle](</docs/v5/install?source=agent#setup>), <https://hack.foo/docs/v5/core>,",
  "[Multiline](",
  "  /docs/v5/install),",
  "> [Quoted multiline](",
  ">   /docs/v5/install),",
  "[example](",
  "",
  "not-a-doc-page)",
  "inline code `[literal](/docs/v5/install)` stays untouched,",
  "multiline code `spans",
  "[literal2](/docs/v5/install)` stay untouched, and [wrapped",
  "guide](/docs/v5/guides/cloud-environments#linux).",
  "",
  "[ref]: </docs/v5/upgrade>",
  "```md",
  "Keep [fenced](/docs/v5/install) untouched inside code fences.",
  "```",
  "> ```md",
  "> Keep [quoted-fenced](/docs/v5/install) untouched inside blockquoted fences.",
  "> ```",
  "- ```md",
  "  Keep [list-fenced](/docs/v5/install) untouched inside list fences.",
  "  ```",
  "- [After list fence](/docs/v5/install)",
  "- ```md",
  "  Keep [unclosed-list-fenced](/docs/v5/install) untouched.",
  "",
  "Outside [After unclosed list fence](/docs/v5/install)",
  "- List paragraph",
  "  continuation line",
  "",
  "  ```md",
  "  Keep [list-para-unclosed](/docs/v5/install) untouched.",
  "",
  "Outside [After list para unclosed](/docs/v5/install)",
].join("\n");
const rewrittenFirstPass = rewriteLinks(linkRewriteFixture, source);
const rewrittenFixture = rewriteMarkdownExportLinks(rewrittenFirstPass);
for (const expectedSnippet of [
  "[Install](https://hack.foo/docs/v5/install.md)",
  "[`hack up`](https://hack.foo/docs/v5/getting-started.md)",
  "[Docs root md](https://hack.foo/docs/v5.md?source=agent)",
  "[Install md](https://hack.foo/docs/v5/install.md?source=agent)",
  "[Install md slash](https://hack.foo/docs/v5/install.md?source=agent)",
  "[Install slash](https://hack.foo/docs/v5/install.md#setup)",
  "[core query](https://hack.foo/docs/v4/core.md?source=agent#commands)",
  "[angle](<https://hack.foo/docs/v5/install.md?source=agent#setup>)",
  "<https://hack.foo/docs/v5/core.md>",
  "[Multiline](\n  https://hack.foo/docs/v5/install.md)",
  "> [Quoted multiline](\n>   https://hack.foo/docs/v5/install.md)",
  "[example](\n\nnot-a-doc-page)",
  "inline code `[literal](/docs/v5/install)` stays untouched",
  "multiline code `spans\n[literal2](/docs/v5/install)` stay untouched",
  "guide](https://hack.foo/docs/v5/guides/cloud-environments.md#linux)",
  "[ref]: <https://hack.foo/docs/v5/upgrade.md>",
  "Keep [fenced](/docs/v5/install) untouched",
  "> Keep [quoted-fenced](/docs/v5/install) untouched",
  "  Keep [list-fenced](/docs/v5/install) untouched",
  "- [After list fence](https://hack.foo/docs/v5/install.md)",
  "  Keep [unclosed-list-fenced](/docs/v5/install) untouched.",
  "Outside [After unclosed list fence](https://hack.foo/docs/v5/install.md)",
  "  Keep [list-para-unclosed](/docs/v5/install) untouched.",
  "Outside [After list para unclosed](https://hack.foo/docs/v5/install.md)",
]) {
  if (!rewrittenFixture.includes(expectedSnippet)) {
    throw new Error(
      `Markdown export link control failed; missing: ${expectedSnippet}`
    );
  }
}

// Heading slugger controls: underscore preservation, HTML entities, code inside
// links, Setext headings, duplicate-with-numeric-suffix collisions, and custom [#id].
const headingFixtureSlugs = extractMarkdownHeadingSlugs(
  [
    "# Top Title",
    "",
    "## A_B",
    "",
    "## A &amp; B",
    "",
    "## [`hack up`](/docs/v5/install)",
    "",
    "Setext Heading",
    "===",
    "",
    "Setext Subheading",
    "---",
    "",
    "---",
    "",
    "## Foo",
    "## Foo 1",
    "## Foo",
    "## Bar",
    "## Bar [#bar-1]",
    "## Bar",
    "## Custom Heading [#custom-anchor]",
  ].join("\n")
);
for (const expectedSlug of [
  "top-title",
  "a_b",
  "a--b",
  "hack-up",
  "setext-heading",
  "setext-subheading",
  "foo",
  "foo-1",
  "foo-2",
  "bar",
  "bar-1",
  "custom-anchor",
]) {
  if (!headingFixtureSlugs.has(expectedSlug)) {
    throw new Error(`Heading slugger control failed; missing: ${expectedSlug}`);
  }
}
for (const forbiddenSlug of ["a-amp-b", "bar-2", "hack-updocsv5install"]) {
  if (headingFixtureSlugs.has(forbiddenSlug)) {
    throw new Error(
      `Heading slugger control failed; unexpected slug emitted: ${forbiddenSlug}`
    );
  }
}

// Title normalization controls: fenced and indented `# comment` lines are never
// treated as headings, leading HTML comments and multiline Setext H1s are
// replaced cleanly without duplicate H1s, and leading prose H1s align to the
// canonical manifest title.
const sampleDocSource = {
  revision: versions.v5.revision,
  label: versions.v5.label,
  file: "docs/example.md",
  explicit: false,
} as const;
const fencedOnlyDoc = ["```sh", "# shell comment", "echo ok", "```"].join("\n");
const renderedFencedOnly = renderMarkdownDocument({
  title: "Shell Example",
  file: "docs/example.md",
  text: fencedOnlyDoc,
  source: sampleDocSource,
});
if (
  !renderedFencedOnly.startsWith("# Shell Example\n\n```sh\n# shell comment\n")
) {
  throw new Error(
    "renderMarkdownDocument treated a fenced `# ` line as a document heading"
  );
}
if (stripLeadingMarkdownH1(fencedOnlyDoc) !== fencedOnlyDoc) {
  throw new Error(
    "stripLeadingMarkdownH1 stripped a `# ` line inside a fenced code block"
  );
}
for (const indentedDoc of [
  "    # Shell comment\n    echo hi",
  "\t# Shell comment\n\techo hi",
]) {
  if (extractLeadingMarkdownH1(indentedDoc) !== null) {
    throw new Error(
      `extractLeadingMarkdownH1 treated an indented code block as a title: ${JSON.stringify(indentedDoc)}`
    );
  }
  if (stripLeadingMarkdownH1(indentedDoc) !== indentedDoc) {
    throw new Error(
      `stripLeadingMarkdownH1 altered an indented code block: ${JSON.stringify(indentedDoc)}`
    );
  }
  const renderedIndented = renderMarkdownDocument({
    title: "Shell Example",
    file: "docs/example.md",
    text: indentedDoc,
    source: sampleDocSource,
  });
  if (!renderedIndented.startsWith(`# Shell Example\n\n${indentedDoc}\n`)) {
    throw new Error(
      `renderMarkdownDocument altered an indented code block: ${JSON.stringify(indentedDoc)}`
    );
  }
}
const commentedH1Doc = "<!-- editorial note -->\n\n# Old Title\n\nBody text.";
if (
  extractLeadingMarkdownH1(commentedH1Doc) !== "Old Title" ||
  normalizeMarkdownTitle(commentedH1Doc, "Canonical Title") !==
    "<!-- editorial note -->\n\n# Canonical Title\n\nBody text." ||
  stripLeadingMarkdownH1(commentedH1Doc) !==
    "<!-- editorial note -->\n\n\nBody text."
) {
  throw new Error("Leading HTML comment H1 normalization control failed");
}
const commentedSetextDoc =
  "Intro paragraph.\n<!-- editorial notes\n======\n-->\n\nAnother paragraph.";
if (
  extractLeadingMarkdownH1(commentedSetextDoc) !== null ||
  stripLeadingMarkdownH1(commentedSetextDoc) !== commentedSetextDoc ||
  normalizeMarkdownTitle(commentedSetextDoc, "Canonical Title") !==
    `# Canonical Title\n\n${commentedSetextDoc}`
) {
  throw new Error(
    "HTML comment containing Setext underline altered leading prose"
  );
}
const commentedFenceDoc = "<!-- comment\n```\n-->\n\n# Old Title\n\nBody.";
if (
  extractLeadingMarkdownH1(commentedFenceDoc) !== "Old Title" ||
  normalizeMarkdownTitle(commentedFenceDoc, "Canonical Title") !==
    "<!-- comment\n```\n-->\n\n# Canonical Title\n\nBody."
) {
  throw new Error(
    "Fence marker inside leading HTML comment hid the real H1 from normalization"
  );
}
const commentedHeadingDoc = "<!--\n## Hidden\n-->\n\n[Jump](#hidden)";
if (extractMarkdownHeadingSlugs(commentedHeadingDoc).has("hidden")) {
  throw new Error(
    "extractMarkdownHeadingSlugs extracted a heading from inside an HTML comment"
  );
}
if (
  extractMarkdownLinkTargets("# Title\n\n    [example](#missing)\n").length !==
  0
) {
  throw new Error(
    "extractMarkdownLinkTargets extracted a link from an indented code block"
  );
}
const setextIndentedCodeDoc = "Title\n=====\n    [literal](/docs/v5/install)";
if (
  rewriteMarkdownExportLinks(setextIndentedCodeDoc) !== setextIndentedCodeDoc ||
  extractMarkdownLinkTargets("Title\n=====\n    [literal](#missing)").length !==
    0
) {
  throw new Error(
    "Indented code immediately after a Setext heading was treated as prose"
  );
}
const blockquotedCommentFenceDoc =
  "> <!--\n> ```\n> -->\n> [real](/docs/v5/install)";
if (
  rewriteMarkdownExportLinks(blockquotedCommentFenceDoc) !==
    "> <!--\n> ```\n> -->\n> [real](https://hack.foo/docs/v5/install.md)" ||
  extractMarkdownLinkTargets(blockquotedCommentFenceDoc)[0] !==
    "/docs/v5/install"
) {
  throw new Error(
    "Fence marker inside a blockquoted HTML comment hid a subsequent link"
  );
}
const htmlBlockSetextDoc =
  "Intro paragraph.\n<div>\n======\n</div>\n\nAnother paragraph.";
if (
  extractLeadingMarkdownH1(htmlBlockSetextDoc) !== null ||
  stripLeadingMarkdownH1(htmlBlockSetextDoc) !== htmlBlockSetextDoc ||
  normalizeMarkdownTitle(htmlBlockSetextDoc, "Canonical Title") !==
    `# Canonical Title\n\n${htmlBlockSetextDoc}` ||
  extractMarkdownHeadingSlugs(htmlBlockSetextDoc).has("intro-paragraph")
) {
  throw new Error(
    "Setext underline inside an HTML block altered leading prose or headings"
  );
}
const listBlockquotedCommentDoc =
  "- > <!--\n  > ```\n  > -->\n  > [real](/docs/v5/install)";
if (
  rewriteMarkdownExportLinks(listBlockquotedCommentDoc) !==
    "- > <!--\n  > ```\n  > -->\n  > [real](https://hack.foo/docs/v5/install.md)" ||
  extractMarkdownLinkTargets(listBlockquotedCommentDoc)[0] !==
    "/docs/v5/install"
) {
  throw new Error(
    "Fence marker inside a list-nested blockquoted HTML comment hid a subsequent link"
  );
}
const tabBlankIndentedCodeDoc = "# Title\n\t\n\t[literal](/docs/v5/install)";
if (
  rewriteMarkdownExportLinks(tabBlankIndentedCodeDoc) !==
    tabBlankIndentedCodeDoc ||
  extractMarkdownLinkTargets(tabBlankIndentedCodeDoc).length !== 0
) {
  throw new Error(
    "Indented code after a tab-only blank line was treated as prose"
  );
}
const indentedLeadingH1HeadingDoc = "   # Old\n  ## Install\n\nText";
const strippedIndentedH1HeadingDoc = stripLeadingMarkdownH1(
  indentedLeadingH1HeadingDoc
);
if (
  strippedIndentedH1HeadingDoc !== "  ## Install\n\nText" ||
  !extractMarkdownHeadingSlugs(strippedIndentedH1HeadingDoc).has("install") ||
  normalizeMarkdownTitle(indentedLeadingH1HeadingDoc, "Canonical Title") !==
    "# Canonical Title\n  ## Install\n\nText"
) {
  throw new Error(
    "Indented leading H1 stripping or normalization altered following heading indentation"
  );
}
const indentedLeadingH1CodeDoc = "   # Old\n    code()\n";
if (
  stripLeadingMarkdownH1(indentedLeadingH1CodeDoc) !== "    code()" ||
  normalizeMarkdownTitle(indentedLeadingH1CodeDoc, "Canonical Title") !==
    "# Canonical Title\n    code()"
) {
  throw new Error(
    "Indented leading H1 stripping or normalization altered following code indentation"
  );
}
const indentedSetextH1Doc = "   Old\n   ===\n  ## Install\n\nText";
if (
  stripLeadingMarkdownH1(indentedSetextH1Doc) !== "  ## Install\n\nText" ||
  normalizeMarkdownTitle(indentedSetextH1Doc, "Canonical Title") !==
    "# Canonical Title\n  ## Install\n\nText"
) {
  throw new Error(
    "Indented Setext H1 stripping or normalization altered following heading indentation"
  );
}
const lowercaseDoctypeSetextDoc =
  "Intro paragraph.\n<!doctype html\n=====\n>\n\nAnother paragraph.";
if (
  extractLeadingMarkdownH1(lowercaseDoctypeSetextDoc) !== null ||
  stripLeadingMarkdownH1(lowercaseDoctypeSetextDoc) !==
    lowercaseDoctypeSetextDoc ||
  normalizeMarkdownTitle(lowercaseDoctypeSetextDoc, "Canonical Title") !==
    `# Canonical Title\n\n${lowercaseDoctypeSetextDoc}` ||
  extractMarkdownHeadingSlugs(lowercaseDoctypeSetextDoc).has("intro-paragraph")
) {
  throw new Error(
    "Setext underline inside a lowercase HTML declaration altered leading prose or headings"
  );
}
const multilineSetextDoc = "First line\nSecond line\n=====\n\nBody text.";
if (
  extractLeadingMarkdownH1(multilineSetextDoc) !== "First line Second line" ||
  normalizeMarkdownTitle(multilineSetextDoc, "Canonical Title") !==
    "# Canonical Title\n\nBody text." ||
  stripLeadingMarkdownH1(multilineSetextDoc) !== "Body text."
) {
  throw new Error("Multiline Setext H1 normalization control failed");
}
const renderedAlignedTitle = renderMarkdownDocument({
  title: "Manifest Title",
  file: "docs/example.md",
  text: "# Source Heading\n\nBody paragraph.",
  source: sampleDocSource,
});
if (
  extractLeadingMarkdownH1(renderedAlignedTitle) !== "Manifest Title" ||
  renderedAlignedTitle.includes("# Source Heading")
) {
  throw new Error(
    "renderMarkdownDocument did not align leading H1 to the manifest title"
  );
}

const publicRoot = resolve(repositoryRoot, "site/public");

interface CheckedLlmsPage {
  readonly slug: string;
  readonly title: string;
  readonly text: string;
}

const descriptionClaimRules: readonly {
  readonly phrase: RegExp;
  readonly requiredInPage: RegExp;
  readonly label: string;
}[] = [
  {
    phrase: /\braw markdown\b/i,
    requiredInPage: /\bmarkdown\b/i,
    label: "raw Markdown",
  },
  {
    phrase: /\bruntime backends?\b/i,
    requiredInPage: /\bbackends?\b/i,
    label: "runtime backend",
  },
  {
    phrase: /\bnative backends?\b/i,
    requiredInPage: /\bnative\b/i,
    label: "native backend",
  },
  {
    phrase: /\breusable project tasks?\b/i,
    requiredInPage: /\btasks?\b/i,
    label: "reusable project tasks",
  },
  {
    phrase: /\bApple Silicon\b/i,
    requiredInPage: /\bApple Silicon\b/i,
    label: "Apple Silicon",
  },
  {
    phrase: /\bvirtualization\b/i,
    requiredInPage: /\bvirtualization\b/i,
    label: "virtualization",
  },
  {
    phrase: /\bDocker\b/i,
    requiredInPage: /\bDocker\b/i,
    label: "Docker",
  },
  {
    phrase: /\bCompose\b/,
    requiredInPage: /\bCompose\b/i,
    label: "Compose",
  },
  {
    phrase: /\bmacOS\b/i,
    requiredInPage: /\bmacOS\b/i,
    label: "macOS",
  },
  {
    phrase: /\bLinux\b/i,
    requiredInPage: /\bLinux\b/i,
    label: "Linux",
  },
  {
    phrase: /\btmux\b/i,
    requiredInPage: /\btmux\b/i,
    label: "tmux",
  },
  {
    phrase: /\bMCP\b/,
    requiredInPage: /\bMCP\b/i,
    label: "MCP",
  },
  {
    phrase: /\bCodex\b/,
    requiredInPage: /\bCodex\b/i,
    label: "Codex",
  },
  {
    phrase: /\bCursor\b/,
    requiredInPage: /\bCursor\b/i,
    label: "Cursor",
  },
  {
    phrase: /\bClaude\b/,
    requiredInPage: /\bClaude\b/i,
    label: "Claude",
  },
  {
    phrase: /\bDaytona\b/,
    requiredInPage: /\bDaytona\b/i,
    label: "Daytona",
  },
  {
    phrase: /\bCodespaces\b/,
    requiredInPage: /\bCodespaces\b/i,
    label: "Codespaces",
  },
  {
    phrase: /\bboat\.dev\b/i,
    requiredInPage: /\bboat\.dev\b/i,
    label: "boat.dev",
  },
  {
    phrase: /\bDesktop\b/,
    requiredInPage: /\bDesktop\b/i,
    label: "Desktop",
  },
  {
    phrase: /\btunnels?\b/i,
    requiredInPage: /\btunnels?\b/i,
    label: "tunnel",
  },
  {
    phrase: /\bdaemons?\b/i,
    requiredInPage: /\bdaemons?\b/i,
    label: "daemon",
  },
  {
    phrase: /\bworktrees?\b/i,
    requiredInPage: /\bworktrees?\b/i,
    label: "worktree",
  },
  {
    phrase: /\bproxy network\b/i,
    requiredInPage: /\bproxy network\b/i,
    label: "proxy network",
  },
  {
    phrase: /\bprereleases?\b/i,
    requiredInPage: /\bprereleases?\b/i,
    label: "prerelease",
  },
];

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

const unsupportedStatusValuePattern =
  /^(?:(?:currently|still|experimental\s+and)\s+)?(?:unsupported|not\s+(?:yet\s+)?supported)(?:$|\s*(?:[—–:;.,(/-]|(?:on|in|for|without|under|with|when|until|outside)\b))/i;
const noStatusValuePattern =
  /^no(?:$|\s*(?:[—–:;.,(/-]|(?:on|in|for|without|under|with|when|until|outside)\b))/i;
const positiveSupportClausePattern =
  /(?<!\bnot\s+(?:yet\s+)?)(?<!\b(?:a|an|the)\s+)\b(?:supported|yes)\b/i;
const statusCellLikeValuePattern =
  /^(?:supported|yes|no|unsupported|not\s+(?:yet\s+)?supported|partial|experimental|beta|preview|available)\b/i;
const statusHeaderPattern =
  /\b(?:status|support(?:ed)?|availab(?:le|ility)|state|compatibility)\b|\?$/i;
const platformStatusHeaderPattern =
  /\b(?:macos|darwin|linux|windows|wsl|docker|cloud|codex|local|native|compose|host|ci|arm64|x86|sandbox)\b/i;
const tableNotesHeaderPattern =
  /\b(?:notes?|details?|description|explanation|reason|fix|example|examples|remarks?|comments?|caveats?|form|forms)\b/i;
const tableReplacementHeaderPattern =
  /\b(?:replacement|replacements|replaced|alternative|alternatives|instead|migration|successor|recommended|preferred|new)\b/i;
const tableSubjectHeaderPattern =
  /\b(?:command|commands|subcommand|subcommands|flag|flags|option|options|field|fields|key|keys|feature|features|workflow|workflows|tool|tools|api|apis|target|targets|name|names|item|items|surface|action|actions|capability|capabilities)\b/i;
const inlineCodeSpanPattern = /`([^`]+)`/g;
const tokenSeparatorOnlyPattern =
  /^[\s,;/|&–—-]*(?:(?:and|or)[\s,;/|&–—-]*)*$/i;
const tokenBoundaryDelimiterPattern = /^[\s,.;:()/—–-]/;

function isNonSubjectHeader(header: string): boolean {
  return (
    tableNotesHeaderPattern.test(header) ||
    tableReplacementHeaderPattern.test(header)
  );
}

function isStatusHeader(header: string): boolean {
  return statusHeaderPattern.test(header) && !isNonSubjectHeader(header);
}

function isUnconditionalUnsupportedStatusValue(cell: string): boolean {
  const unsupportedMatch = unsupportedStatusValuePattern.exec(cell);
  const noMatch = unsupportedMatch ? null : noStatusValuePattern.exec(cell);
  const match = unsupportedMatch ?? noMatch;
  if (!match) {
    return false;
  }
  const remainder = cell.slice(match[0].length);
  return !positiveSupportClausePattern.test(remainder);
}

interface TableColumnLayout {
  readonly subjectIndices: number[];
  readonly statusIndices: number[];
  readonly matchMode: "all" | "any";
}

function classifyTableColumns(row: MarkdownTableRow): {
  readonly explicitSubject: number[];
  readonly explicitStatus: number[];
  readonly unclassified: number[];
} {
  const explicitSubject: number[] = [];
  const explicitStatus: number[] = [];
  const unclassified: number[] = [];
  for (let i = 0; i < row.cells.length; i += 1) {
    const header = row.headers[i] ?? "";
    if (isNonSubjectHeader(header)) {
      continue;
    }
    if (isStatusHeader(header)) {
      explicitStatus.push(i);
    } else if (tableSubjectHeaderPattern.test(header)) {
      explicitSubject.push(i);
    } else {
      unclassified.push(i);
    }
  }
  return { explicitSubject, explicitStatus, unclassified };
}

function resolveTableColumnLayout(row: MarkdownTableRow): TableColumnLayout {
  const { explicitSubject, explicitStatus, unclassified } =
    classifyTableColumns(row);
  if (explicitSubject.length > 0) {
    const extraStatus =
      explicitStatus.length > 0
        ? unclassified.filter(
            (i) =>
              platformStatusHeaderPattern.test(row.headers[i] ?? "") ||
              statusCellLikeValuePattern.test(row.cells[i] ?? "")
          )
        : unclassified;
    return {
      subjectIndices: explicitSubject,
      statusIndices: [...explicitStatus, ...extraStatus],
      matchMode: "all",
    };
  }
  if (explicitStatus.length > 0) {
    return {
      subjectIndices: unclassified.length === 1 ? unclassified : [],
      statusIndices: explicitStatus,
      matchMode: "all",
    };
  }
  if (row.cells.length === 2 && unclassified.length === 2) {
    return {
      subjectIndices: unclassified,
      statusIndices: unclassified,
      matchMode: "any",
    };
  }
  return { subjectIndices: [], statusIndices: [], matchMode: "all" };
}

function tableSubjectCellNamesToken(cell: string, token: string): boolean {
  const cellTokens = Array.from(cell.matchAll(inlineCodeSpanPattern), (m) =>
    (m[1] ?? "").trim()
  ).filter((value) => value.length > 0);
  if (!cellTokens.includes(token)) {
    return false;
  }
  if (cellTokens.length === 1) {
    return true;
  }
  const withoutTokens = cell.replace(inlineCodeSpanPattern, "");
  if (tokenSeparatorOnlyPattern.test(withoutTokens)) {
    return true;
  }
  const backtickToken = `\`${token}\``;
  return (
    cell === backtickToken ||
    (cell.startsWith(backtickToken) &&
      tokenBoundaryDelimiterPattern.test(cell.slice(backtickToken.length)))
  );
}

function isTokenMarkedUnsupportedInTableRow(
  row: MarkdownTableRow,
  token: string
): boolean {
  const layout = resolveTableColumnLayout(row);
  if (layout.statusIndices.length === 0 || layout.subjectIndices.length === 0) {
    return false;
  }
  const unsupportedIndices: number[] = [];
  let nonEmptyCount = 0;
  for (const i of layout.statusIndices) {
    const cell = row.cells[i] ?? "";
    if (!cell) {
      continue;
    }
    nonEmptyCount += 1;
    if (isUnconditionalUnsupportedStatusValue(cell)) {
      unsupportedIndices.push(i);
    }
  }
  if (unsupportedIndices.length === 0) {
    return false;
  }
  if (
    layout.matchMode === "all" &&
    unsupportedIndices.length !== nonEmptyCount
  ) {
    return false;
  }
  const subjectIndices =
    layout.matchMode === "any"
      ? layout.subjectIndices.filter((k) => !unsupportedIndices.includes(k))
      : layout.subjectIndices;
  return subjectIndices.some((k) =>
    tableSubjectCellNamesToken(row.cells[k] ?? "", token)
  );
}

function isTokenMarkedUnsupportedInPage(
  prose: MarkdownProseExtract,
  token: string
): boolean {
  const escaped = escapeRegExp(`\`${token}\``);
  const preTokenUnsupported = new RegExp(
    `\\bunsupported\\s+(?:(?:for|with|command|flag|field|option)\\s+)?${escaped}`,
    "i"
  );
  const postTokenUnsupported = new RegExp(
    `${escaped}\\s+(?:is|are)\\s+(?:currently\\s+|still\\s+|experimental\\s+and\\s+)?unsupported\\b`,
    "i"
  );
  if (
    prose.blocks.some(
      (block) =>
        preTokenUnsupported.test(block) || postTokenUnsupported.test(block)
    )
  ) {
    return true;
  }
  return prose.tableRows.some((row) =>
    isTokenMarkedUnsupportedInTableRow(row, token)
  );
}

/**
 * Mechanical fidelity check for `llms.txt` index descriptions:
 * 1. v5 descriptions must not name retired v4 automation commands.
 * 2. Every backticked code token named in a description must appear in the page.
 * 3. Descriptions must not cite a backticked token that page prose or a GFM table row
 *    explicitly marks as `unsupported` (describe limitations in prose rather than indexing
 *    an unsupported command in backticks or relying on prose-polarity heuristics).
 * 4. High-signal feature/platform claims (`descriptionClaimRules`) must appear in the page.
 */
function assertLlmsDescriptionMatchesPage(input: {
  readonly version: DocsVersion;
  readonly slug: string;
  readonly description: string;
  readonly pageText: string;
}): void {
  const normalizedPage = input.pageText.replace(/\s+/g, " ");
  if (input.version === "v5" && retiredAutomation.test(input.description)) {
    throw new Error(
      `llms.txt description for v5/${input.slug} names retired v4 command`
    );
  }
  const tokens = extractBacktickCodeTokens(input.description);
  const prose: MarkdownProseExtract =
    tokens.length > 0
      ? extractMarkdownProse(input.pageText)
      : { blocks: [], tableRows: [] };
  for (const token of tokens) {
    if (!normalizedPage.includes(token)) {
      throw new Error(
        `llms.txt description for ${input.version}/${input.slug} names \`${token}\`, which does not appear in the page`
      );
    }
    if (isTokenMarkedUnsupportedInPage(prose, token)) {
      throw new Error(
        `llms.txt description for ${input.version}/${input.slug} cites \`${token}\`, which the page marks as unsupported; describe the limitation in prose without naming \`${token}\` in backticks`
      );
    }
  }
  for (const rule of descriptionClaimRules) {
    if (
      rule.phrase.test(input.description) &&
      !rule.requiredInPage.test(normalizedPage)
    ) {
      throw new Error(
        `llms.txt description for ${input.version}/${input.slug} claims "${rule.label}", which is absent from the page`
      );
    }
  }
}

function assertLlmsEntriesValid(input: {
  readonly version: DocsVersion;
  readonly text: string;
  readonly pages: readonly CheckedLlmsPage[];
}): void {
  const pageByUrl = new Map<string, CheckedLlmsPage>();
  for (const page of input.pages) {
    if (!getCuratedLlmsDescription(input.version, page.slug)) {
      throw new Error(
        `Missing curated llms.txt description for ${input.version}/${page.slug}`
      );
    }
    pageByUrl.set(documentMarkdownUrl(input.version, page.slug), page);
  }
  const listedDocUrls = new Set<string>();
  for (const match of input.text.matchAll(
    /^- \[([^\]]+)\]\((https:\/\/hack\.foo\/docs\/[^)]+)\): (.+)$/gm
  )) {
    const linkTitle = (match[1] ?? "").trim();
    const url = match[2] ?? "";
    const description = (match[3] ?? "").trim();
    if (!description) {
      throw new Error(`Empty llms.txt description for ${url}`);
    }
    if (listedDocUrls.has(url)) {
      throw new Error(`Duplicate llms.txt entry: ${url}`);
    }
    listedDocUrls.add(url);
    const page = pageByUrl.get(url);
    if (!page) {
      throw new Error(
        `Unexpected page listed in ${input.version}/llms.txt: ${url}`
      );
    }
    if (linkTitle !== page.title) {
      throw new Error(
        `llms.txt link title mismatch for ${url}: "${linkTitle}" !== "${page.title}"`
      );
    }
    assertLlmsDescriptionMatchesPage({
      version: input.version,
      slug: page.slug,
      description,
      pageText: page.text,
    });
  }
  for (const page of input.pages) {
    const expectedUrl = documentMarkdownUrl(input.version, page.slug);
    if (!listedDocUrls.has(expectedUrl)) {
      throw new Error(
        `Page missing from ${input.version}/llms.txt: ${expectedUrl}`
      );
    }
  }
  if (listedDocUrls.size !== input.pages.length) {
    throw new Error(
      `${input.version}/llms.txt listed ${listedDocUrls.size} doc URLs, expected ${input.pages.length}`
    );
  }
}

async function assertValidLlmsIndex(input: {
  readonly version: DocsVersion;
  readonly text: string;
  readonly pages: readonly CheckedLlmsPage[];
}): Promise<void> {
  if (Buffer.byteLength(input.text, "utf8") > 25_000) {
    throw new Error(`llms.txt too large for single fetch: ${input.version}`);
  }
  const requiredGroups =
    input.version === "v5"
      ? [
          "Start here",
          "Guides",
          "Cloud environments",
          "Recipes",
          "Native",
          "Reference",
        ]
      : ["Start here", "Guides", "Cloud environments", "Reference"];
  for (const group of requiredGroups) {
    if (!input.text.includes(`## ${group}\n`)) {
      throw new Error(`Missing llms.txt group (${input.version}): ${group}`);
    }
  }
  const urls = extractHackFooUrls(input.text);
  if (urls.length === 0) {
    throw new Error(`llms.txt has no URLs: ${input.version}`);
  }
  for (const rawUrl of urls) {
    const pathname = new URL(rawUrl).pathname;
    const diskPath = resolve(publicRoot, pathname.slice(1));
    if (!(await Bun.file(diskPath).exists())) {
      throw new Error(`Dead link in ${input.version}/llms.txt: ${rawUrl}`);
    }
  }
  assertLlmsEntriesValid(input);
}

const markdownContents = new Map<string, string>();
const markdownHeadings = new Map<string, Set<string>>();
let markdownTwinsChecked = 0;
for (const version of ["v4", "v5"] as const) {
  const manifest = versions[version];
  const versionEntries = [
    ...manifest.entries
      .filter(
        (entry) => !manifest.editorial.some((page) => page.slug === entry.slug)
      )
      .map((entry) => ({ slug: entry.slug, title: entry.title })),
    ...manifest.editorial.map((page) => ({
      slug: page.slug,
      title: page.title,
    })),
  ];
  const checkedPages: CheckedLlmsPage[] = [];
  for (const { slug, title } of versionEntries) {
    const route = documentMarkdownRoute(version, slug);
    const file = Bun.file(resolve(publicRoot, route.slice(1)));
    if (!(await file.exists())) {
      throw new Error(`Missing raw Markdown twin: ${route}`);
    }
    const text = await file.text();
    const leadingH1 = extractLeadingMarkdownH1(text);
    if (!leadingH1) {
      throw new Error(`Raw Markdown twin missing leading H1 heading: ${route}`);
    }
    if (leadingH1 !== title) {
      throw new Error(
        `Raw Markdown twin H1 disagrees with manifest title for ${route}: "${leadingH1}" !== "${title}"`
      );
    }
    if (publishedTerminology(text) !== text) {
      throw new Error(`Obsolete terminology in raw Markdown twin: ${route}`);
    }
    if (version === "v5") {
      assertExplicitAgentContent(text);
      assertNoObsoleteInstallRecipe(text);
      assertPinnedInstallers({
        text,
        tag: installerTag,
        source: `Raw Markdown twin ${route}`,
      });
    }
    markdownContents.set(route, text);
    markdownHeadings.set(route, extractMarkdownHeadingSlugs(text));
    checkedPages.push({ slug, title, text });
    markdownTwinsChecked += 1;
  }
  const indexText = await Bun.file(
    resolve(publicRoot, `${version}/llms.txt`)
  ).text();
  await assertValidLlmsIndex({ version, text: indexText, pages: checkedPages });
}

function assertValidMarkdownLinkTarget(
  route: string,
  target: string,
  selfHeadings: ReadonlySet<string> | undefined
): boolean {
  if (target.startsWith("#")) {
    const anchor = decodeURIComponent(target.slice(1));
    if (anchor && selfHeadings && !selfHeadings.has(anchor)) {
      throw new Error(`Broken same-page fragment in ${route}: ${target}`);
    }
    return true;
  }
  if (/^\/docs\/(?:v4|v5)(?:\.md|\/|\?|#|$)/.test(target)) {
    throw new Error(`Unrewritten relative docs link in ${route}: ${target}`);
  }
  if (!target.startsWith("https://hack.foo/docs/")) {
    return false;
  }
  const parsed = new URL(target);
  if (!/^\/docs\/(?:v4|v5)(?:\/|$|\.)/.test(parsed.pathname)) {
    return false;
  }
  if (!parsed.pathname.endsWith(".md")) {
    throw new Error(`Non-.md internal docs link in ${route}: ${target}`);
  }
  const targetHeadings = markdownHeadings.get(parsed.pathname);
  if (!targetHeadings) {
    throw new Error(`Dead internal .md link in ${route}: ${target}`);
  }
  if (parsed.hash) {
    const anchor = decodeURIComponent(parsed.hash.slice(1));
    if (!targetHeadings.has(anchor)) {
      throw new Error(`Broken internal .md fragment in ${route}: ${target}`);
    }
  }
  return true;
}

function assertValidMarkdownInternalLinks(route: string, text: string): number {
  let checkedLinks = 0;
  const selfHeadings = markdownHeadings.get(route);
  for (const target of extractMarkdownLinkTargets(text)) {
    if (assertValidMarkdownLinkTarget(route, target, selfHeadings)) {
      checkedLinks += 1;
    }
  }
  return checkedLinks;
}

let internalMarkdownLinksChecked = 0;
for (const [route, text] of markdownContents) {
  internalMarkdownLinksChecked += assertValidMarkdownInternalLinks(route, text);
}

// Negative controls: relative version-root .md links and broken cross/same-page fragments must fail.
for (const [route, invalidMarkdown, expectedError] of [
  [
    "/docs/v5/install.md",
    "See [relative root](/docs/v5.md?source=agent).",
    /Unrewritten relative docs link/,
  ],
  [
    "/docs/v5/install.md",
    "See [broken](https://hack.foo/docs/v5/install.md#not-a-real-heading).",
    /Broken internal \.md fragment/,
  ],
  [
    "/docs/v5/install.md",
    "See [same-page broken](#not-a-real-heading).",
    /Broken same-page fragment/,
  ],
] as const) {
  let caughtMessage: string | null = null;
  try {
    assertValidMarkdownInternalLinks(route, invalidMarkdown);
  } catch (error) {
    caughtMessage = error instanceof Error ? error.message : String(error);
  }
  if (!(caughtMessage && expectedError.test(caughtMessage))) {
    throw new Error(
      `Invalid internal .md link negative control failed (${invalidMarkdown}): got ${caughtMessage ?? "no error"}`
    );
  }
}

// Positive controls: plural "backends" satisfies "runtime backends",
// supported commands remain accepted even when another token on the page is marked unsupported
// (e.g. `hack mcp install` on Integrations, `hack help` on CLI, `hackdance/hack:slim` on Env),
// unsupported wording inside code/HTML comments does not taint a supported token,
// and Codex cloud limitations described in prose without naming `hack up` pass.
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "core",
  description: "Compare runtime backends.",
  pageText: "# Core concepts\n\nThis page compares available backends.\n",
});
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "integrations",
  description: "Register the stdio MCP server with `hack mcp install`.",
  pageText: markdownContents.get("/docs/v5/integrations.md") ?? "",
});
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "cli",
  description: "Inspect commands with `hack help`.",
  pageText: markdownContents.get("/docs/v5/cli.md") ?? "",
});
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "env",
  description: "Use `hackdance/hack:slim` in managed containers.",
  pageText: markdownContents.get("/docs/v5/env.md") ?? "",
});
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "guides/cloud-codex",
  description:
    "Status and limitations for OpenAI Codex cloud (Compose runtime unsupported without Docker; unverified slim env-only workflow).",
  pageText: markdownContents.get("/docs/v5/guides/cloud-codex.md") ?? "",
});
assertLlmsDescriptionMatchesPage({
  version: "v5",
  slug: "example",
  description: "Run `hack ok` safely.",
  pageText: [
    "# Example",
    "",
    "Run `hack ok`.",
    "",
    "<!-- unsupported `hack ok` -->",
    "",
    "```md",
    "This example mentions unsupported `hack ok` in code.",
    "```",
  ].join("\n"),
});

// GFM table controls: pipe-less, piped, reversed, boolean Supported, and replacement-column tables
// must reject the unsupported subject command while accepting the supported/replacement command.
for (const tableCase of [
  {
    name: "pipe-less table",
    pageText: [
      "# Example",
      "",
      "Command | Status",
      "--- | ---",
      "`hack old` | unsupported",
      "`hack ok` | supported",
    ].join("\n"),
  },
  {
    name: "piped table",
    pageText: [
      "# Example",
      "",
      "| Command | Status |",
      "| --- | --- |",
      "| `hack old` | unsupported |",
      "| `hack ok` | supported |",
    ].join("\n"),
  },
  {
    name: "reversed Status | Command table",
    pageText: [
      "# Example",
      "",
      "Status | Command",
      "--- | ---",
      "Unsupported | `hack old`",
      "Supported | `hack ok`",
    ].join("\n"),
  },
  {
    name: "Supported No/Yes table",
    pageText: [
      "# Example",
      "",
      "Command | Supported",
      "--- | ---",
      "`hack old` | No",
      "`hack ok` | Yes",
    ].join("\n"),
  },
  {
    name: "3-column Replacement table",
    pageText: [
      "# Example",
      "",
      "Command | Status | Replacement",
      "--- | --- | ---",
      "`hack old` | Unsupported | `hack ok`",
    ].join("\n"),
  },
  {
    name: "Command | Status | Notes with Unsupported note on Supported row",
    pageText: [
      "# Example",
      "",
      "Command | Status | Notes",
      "--- | --- | ---",
      "`hack ok` | Supported | Unsupported options are ignored",
      "`hack old` | Unsupported | Removed in v5",
    ].join("\n"),
  },
  {
    name: "Replacement | Status | Legacy command table",
    pageText: [
      "# Example",
      "",
      "Replacement | Status | Legacy command",
      "--- | --- | ---",
      "`hack ok` | Unsupported | `hack old`",
    ].join("\n"),
  },
  {
    name: "multi-status table with qualified partial support",
    pageText: [
      "# Example",
      "",
      "Command | Local status | Cloud status",
      "--- | --- | ---",
      "`hack ok` | Supported only on macOS | Unsupported",
      "`hack old` | Unsupported | Unsupported",
    ].join("\n"),
  },
  {
    name: "Legacy command | Legacy status | Replacement | Replacement status table",
    pageText: [
      "# Example",
      "",
      "Legacy command | Legacy status | Replacement | Replacement status",
      "--- | --- | --- | ---",
      "`hack old` | Unsupported | `hack ok` | Supported",
    ].join("\n"),
  },
  {
    name: "platform-qualified support question columns",
    pageText: [
      "# Example",
      "",
      "Command | Supported on Linux? | Supported on macOS?",
      "--- | --- | ---",
      "`hack old` | No | No",
      "`hack ok` | Yes | No",
    ].join("\n"),
  },
  {
    name: "platform columns without Status header",
    pageText: [
      "# Example",
      "",
      "Command | macOS | Linux",
      "--- | --- | ---",
      "`hack old` | Unsupported | Unsupported",
      "`hack ok` | Supported | Unsupported",
    ].join("\n"),
  },
  {
    name: "availability question columns",
    pageText: [
      "# Example",
      "",
      "Command | Available on Linux? | Available on macOS?",
      "--- | --- | ---",
      "`hack old` | No | No",
      "`hack ok` | Yes | No",
    ].join("\n"),
  },
  {
    name: "mixed explicit and bare platform columns",
    pageText: [
      "# Example",
      "",
      "Command | Supported on Linux? | macOS",
      "--- | --- | ---",
      "`hack old` | No | Unsupported",
      "`hack ok` | No | Supported",
    ].join("\n"),
  },
  {
    name: "single cell with partial platform support",
    pageText: [
      "# Example",
      "",
      "Command | Status",
      "--- | ---",
      "`hack old` | Unsupported on Windows; not supported on Linux",
      "`hack ok` | Unsupported on Windows; supported on Linux",
    ].join("\n"),
  },
  {
    name: "status table with non-status metadata column",
    pageText: [
      "# Example",
      "",
      "Command | Status | Owner",
      "--- | --- | ---",
      "`hack old` | Unsupported | Platform team",
      "`hack ok` | Supported | Platform team",
    ].join("\n"),
  },
]) {
  assertLlmsDescriptionMatchesPage({
    version: "v5",
    slug: "example",
    description: "Run `hack ok` safely.",
    pageText: tableCase.pageText,
  });
  let tableError: string | null = null;
  try {
    assertLlmsDescriptionMatchesPage({
      version: "v5",
      slug: "example",
      description: "Run `hack old` safely.",
      pageText: tableCase.pageText,
    });
  } catch (error) {
    tableError = error instanceof Error ? error.message : String(error);
  }
  if (
    !(
      tableError &&
      /cites `hack old`, which the page marks as unsupported/.test(tableError)
    )
  ) {
    throw new Error(
      `GFM table negative control failed (${tableCase.name}): got ${tableError ?? "no error"}`
    );
  }
}

// Negative controls: inaccurate llms.txt descriptions must fail for the expected reason.
for (const badDesc of [
  {
    version: "v5" as const,
    slug: "guides/run-commands",
    description:
      "Choose between `hack exec`, `hack host exec`, and `hack env exec`.",
    route: "/docs/v5/guides/run-commands.md",
    expectedError: /names `hack env exec`/,
  },
  {
    version: "v5" as const,
    slug: "guides/project-helpers",
    description:
      "Configure host-side helper processes and reusable project tasks.",
    route: "/docs/v5/guides/project-helpers.md",
    expectedError: /claims "reusable project tasks"/,
  },
  {
    version: "v4" as const,
    slug: "agent-handoff",
    description:
      "Context, guardrails, and raw Markdown URLs for handing a Hack repo to an agent.",
    route: "/docs/v4/agent-handoff.md",
    expectedError: /claims "raw Markdown"/,
  },
  {
    version: "v4" as const,
    slug: "core",
    description: "Core concepts: services, routing/TLS, and runtime backends.",
    route: "/docs/v4/core.md",
    expectedError: /claims "runtime backend"/,
  },
  {
    version: "v4" as const,
    slug: "core",
    description: "Support for Docker and Apple Silicon virtualization engines.",
    route: "/docs/v4/core.md",
    expectedError: /claims "(?:Docker|Apple Silicon|virtualization)"/,
  },
  {
    version: "v5" as const,
    slug: "integrations",
    description: "Enable instruction injection with `hack setup sync`.",
    route: "/docs/v5/integrations.md",
    expectedError: /names retired v4 command/,
  },
  {
    version: "v5" as const,
    slug: "guides/cloud-codex",
    description: "Run `hack up` in OpenAI Codex cloud without Docker.",
    route: "/docs/v5/guides/cloud-codex.md",
    expectedError: /cites `hack up`, which the page marks as unsupported/,
  },
  {
    version: "v5" as const,
    slug: "guides/cloud-codex",
    description:
      "OpenAI Codex cloud no longer says that `hack up` is unsupported.",
    route: "/docs/v5/guides/cloud-codex.md",
    expectedError: /cites `hack up`, which the page marks as unsupported/,
  },
  {
    version: "v5" as const,
    slug: "cli",
    description: "Invoke `dispatch run` from the Hack CLI.",
    route: "/docs/v5/cli.md",
    expectedError: /cites `dispatch run`, which the page marks as unsupported/,
  },
  {
    version: "v5" as const,
    slug: "reference/authored-schema-fields",
    description: "Configure `remotes` in native-authored schemas.",
    route: "/docs/v5/reference/authored-schema-fields.md",
    expectedError: /cites `remotes`, which the page marks as unsupported/,
  },
]) {
  const pageText = markdownContents.get(badDesc.route);
  if (!pageText) {
    throw new Error(
      `Inaccurate llms.txt negative control missing generated page: ${badDesc.route}`
    );
  }
  let caughtMessage: string | null = null;
  try {
    assertLlmsDescriptionMatchesPage({
      version: badDesc.version,
      slug: badDesc.slug,
      description: badDesc.description,
      pageText,
    });
  } catch (error) {
    caughtMessage = error instanceof Error ? error.message : String(error);
  }
  if (!(caughtMessage && badDesc.expectedError.test(caughtMessage))) {
    throw new Error(
      `Inaccurate llms.txt description negative control failed (${badDesc.version}/${badDesc.slug}): got ${caughtMessage ?? "no error"}`
    );
  }
}

// Negative control: dead link in llms.txt must fail specifically on the filesystem check.
let deadLinkMessage: string | null = null;
try {
  await assertValidLlmsIndex({
    version: "v5",
    text: [
      "# Hack v5",
      "",
      "## Start here",
      "",
      "- [Install](https://hack.foo/docs/v5/does-not-exist.md): Install the Hack CLI.",
      "",
      "## Guides",
      "",
      "## Cloud environments",
      "",
      "## Recipes",
      "",
      "## Native",
      "",
      "## Reference",
      "",
    ].join("\n"),
    pages: [
      {
        slug: "install",
        title: "Install",
        text: "# Install\n\nInstall the Hack CLI.\n",
      },
    ],
  });
} catch (error) {
  deadLinkMessage = error instanceof Error ? error.message : String(error);
}
if (
  !(deadLinkMessage && /^Dead link in v5\/llms\.txt:/.test(deadLinkMessage))
) {
  throw new Error(
    `llms.txt dead-link negative control failed: got ${deadLinkMessage ?? "no error"}`
  );
}
console.log(
  `Per-page raw Markdown twins (${markdownTwinsChecked} pages, ${internalMarkdownLinksChecked} internal links/fragments) and grouped llms.txt link checks passed.`
);

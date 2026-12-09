/**
 * Reads test code for the two things that keep a test file in the macOS pool,
 * and checks the pool table (`scripts/test-pools.json`) against them
 * (HACK-3043).
 *
 * The files are parsed with the TypeScript compiler. Only code counts: a word
 * in a comment or a string is not seen, and type positions and type-only
 * imports count for nothing.
 *
 * 1. The file reads the host platform: `process.platform` or the `platform()`
 *    of `node:os` (`macTest`, `test.skipIf(process.platform ...)`).
 * 2. The file starts the CLI and asserts on a path, a link or a file mode.
 *    That kind of test has found Mac-only failures (a temp folder behind a
 *    symlink, a volume that ignores case) although nothing in it names a
 *    platform. "Starts the CLI" means it reaches code that names the entry
 *    point `index.ts`. "Asserts on" is read from the file's own code and is
 *    coarse on purpose, see {@link pathAssertion}: keeping a file on macOS
 *    that does not need it costs minutes, the other mistake loses coverage.
 *
 * For the platform read and the entry point the file's imports are followed
 * through test-suite modules by name, not by module: a helper module with
 * one platform-gated function gates only the tests that import that function,
 * directly or through what it calls. A top-level statement of an imported
 * module counts for every importer, because it runs on import. Product code
 * under `src/` is not followed; the test decides what it observes.
 *
 * Run `bun scripts/test-pool-scan.ts` to print what the table lacks, and
 * `bun scripts/test-pool-scan.ts --write` to bring its scanned parts in line
 * with the code. Neither executes test or product code.
 */
import { existsSync, readFileSync } from "node:fs";
import { dirname, relative, resolve, sep } from "node:path";
import ts from "typescript";
import {
  formatTestPoolTable,
  parseTestPoolTable,
  TEST_POOL_TABLE_PARTS,
  TEST_POOL_TABLE_PATH,
  type TestPoolTable,
  type TestPoolTablePart,
  testPoolTablePaths,
} from "./test-pools.ts";
import {
  BOTH_POOL_FILES,
  listGitTestFiles,
  TEST_SUITES,
} from "./test-shard-plan.ts";

/** A place in code a test file reaches, and how it reaches it. */
export type CodePlace = {
  /** Repository-relative module that holds the place. */
  readonly file: string;
  /** One-based line in that module. */
  readonly line: number;
  /** The imported names followed from the test file to it, in order. */
  readonly through: readonly string[];
};

/** The first thing in a test file's own code that asserts on the filesystem. */
export type PathAssertion = {
  readonly kind: "link" | "mode" | "path";
  /** The call or property that counts, e.g. `lstat`, `chmod`, `toBe`. */
  readonly name: string;
  /** One-based line in the test file. */
  readonly line: number;
};

/** What the code of one test file says about the pool it needs. */
export type TestPoolSignals = {
  /** Where it reads the host platform. */
  readonly platform: CodePlace | null;
  /** Where the CLI entry point it starts is named. */
  readonly cli: CodePlace | null;
  /** Where its own code asserts on a path, a link or a file mode. */
  readonly assertion: PathAssertion | null;
};

/** The table part the code puts a file in; null leaves it to the table. */
export function scannedPoolPart(
  signals: TestPoolSignals | undefined
): "macos_platform" | "macos_cli_paths" | null {
  if (signals?.platform) {
    return "macos_platform";
  }
  return signals?.cli && signals.assertion ? "macos_cli_paths" : null;
}

/** A top-level statement of a module, with what its code refers to. */
type Declaration = {
  /** The names it declares; none for a statement that only runs. */
  readonly names: readonly string[];
  /** Identifiers its code refers to, apart from property and declared names. */
  readonly references: ReadonlySet<string>;
  /** Test-suite modules it loads with `import()` or `require()`. */
  readonly loads: readonly string[];
  /** One-based line of its first platform read, if any. */
  readonly read: number | null;
  /** One-based line where it first names the CLI entry point, if it does. */
  readonly entry: number | null;
  /**
   * The part that runs when the module is imported, outside function bodies
   * (a variable initializer, a class's static parts); null when there is
   * none. A named statement runs it even for an importer of another name.
   */
  readonly eager: EagerCode | null;
};

/**
 * The import-time part of one top-level statement: the names it calls and
 * the modules it loads outside function bodies, and its first platform read
 * there. A name it only refers to (`{ run: prepare }`) is not run on import;
 * naming the CLI entry point is not starting the CLI.
 */
type EagerCode = {
  readonly calls: ReadonlySet<string>;
  readonly loads: readonly string[];
  readonly read: number | null;
};

/**
 * The local name a call, `new` or tagged template runs: the callee's leftmost
 * identifier (`f()`, `ns.f()`, `new C()`); null for anything else.
 */
function calledName(node: ts.Node): string | null {
  let callee: ts.Expression;
  if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
    callee = node.expression;
  } else if (ts.isTaggedTemplateExpression(node)) {
    callee = node.tag;
  } else {
    return null;
  }
  for (;;) {
    if (
      ts.isPropertyAccessExpression(callee) ||
      ts.isElementAccessExpression(callee) ||
      ts.isParenthesizedExpression(callee) ||
      ts.isNonNullExpression(callee)
    ) {
      callee = callee.expression;
      continue;
    }
    return ts.isIdentifier(callee) ? callee.text : null;
  }
}

/**
 * Whether `node` holds code that runs later rather than when its statement
 * runs: a function body, or an instance property initializer.
 */
function isDeferredCode(node: ts.Node): boolean {
  if (ts.isFunctionLike(node)) {
    return true;
  }
  return (
    ts.isPropertyDeclaration(node) &&
    !(ts.getCombinedModifierFlags(node) & ts.ModifierFlags.Static)
  );
}

/** What a local name of a module is bound to in another module. */
type Binding = {
  readonly module: string;
  /** The exported name, `default`, or `*` for the whole module. */
  readonly name: string;
};

type Reexport = {
  readonly module: string;
  /** Exported name to the name in `module`; null re-exports everything. */
  readonly names: ReadonlyMap<string, string> | null;
};

type ModuleInfo = {
  readonly tree: ts.SourceFile;
  readonly declarations: readonly Declaration[];
  readonly imports: ReadonlyMap<string, Binding>;
  /** Exported name to the local name it stands for (`export { a as b }`). */
  readonly aliases: ReadonlyMap<string, string>;
  readonly reexports: readonly Reexport[];
  /** Every test-suite module this one imports, in any form. */
  readonly modules: readonly string[];
};

const OS_MODULES = new Set(["node:os", "os"]);
/** The CLI entry point, as a path a test passes to `bun`. */
const CLI_ENTRY = /(?:^|\/)index\.ts$/;
const MODULE_SUFFIXES = ["", ".ts", "/index.ts"];

function inTestSuite(path: string): boolean {
  return TEST_SUITES.some(
    (suite) => suite.root === "." || path.startsWith(`${suite.root}/`)
  );
}

/** `process`, or `globalThis.process`. */
function isProcess(node: ts.Expression): boolean {
  return (
    (ts.isIdentifier(node) && node.text === "process") ||
    (ts.isPropertyAccessExpression(node) && node.name.text === "process")
  );
}

/** Names bound to `node:os` and to its `platform` function in one module. */
type OsNames = {
  readonly namespaces: Set<string>;
  readonly platform: Set<string>;
};

function isPlatformRead(node: ts.Node, os: OsNames): boolean {
  if (ts.isPropertyAccessExpression(node)) {
    return node.name.text === "platform" && isProcess(node.expression);
  }
  if (ts.isElementAccessExpression(node)) {
    return (
      ts.isStringLiteralLike(node.argumentExpression) &&
      node.argumentExpression.text === "platform" &&
      isProcess(node.expression)
    );
  }
  if (ts.isCallExpression(node)) {
    const callee = node.expression;
    if (ts.isIdentifier(callee)) {
      return os.platform.has(callee.text);
    }
    return (
      ts.isPropertyAccessExpression(callee) &&
      callee.name.text === "platform" &&
      ts.isIdentifier(callee.expression) &&
      os.namespaces.has(callee.expression.text)
    );
  }
  if (
    ts.isVariableDeclaration(node) &&
    ts.isObjectBindingPattern(node.name) &&
    node.initializer
  ) {
    const source = node.initializer;
    const fromHost =
      isProcess(source) ||
      (ts.isIdentifier(source) && os.namespaces.has(source.text));
    return (
      fromHost &&
      node.name.elements.some((element) => {
        const property = element.propertyName ?? element.name;
        return ts.isIdentifier(property) && property.text === "platform";
      })
    );
  }
  return false;
}

/** Whether `node` is text of a string or template that names the CLI entry. */
function isCliEntry(node: ts.Node): boolean {
  return (
    (ts.isStringLiteralLike(node) ||
      ts.isTemplateMiddle(node) ||
      ts.isTemplateTail(node)) &&
    CLI_ENTRY.test(node.text)
  );
}

/** Whether `node` names a property or declares a name, and so refers to nothing. */
function isNameOnly(node: ts.Identifier): boolean {
  const parent = node.parent as ts.Node & {
    readonly name?: ts.Node;
    readonly propertyName?: ts.Node;
  };
  if (parent.propertyName === node) {
    return true;
  }
  return parent.name === node && !ts.isShorthandPropertyAssignment(parent);
}

function bindingNames(name: ts.BindingName, into: string[]): void {
  if (ts.isIdentifier(name)) {
    into.push(name.text);
    return;
  }
  for (const element of name.elements) {
    if (!ts.isOmittedExpression(element)) {
      bindingNames(element.name, into);
    }
  }
}

/** The names a top-level statement declares. */
function declaredNames(statement: ts.Statement): string[] {
  const names: string[] = [];
  if (ts.isVariableStatement(statement)) {
    for (const declaration of statement.declarationList.declarations) {
      bindingNames(declaration.name, names);
    }
  } else if (
    (ts.isFunctionDeclaration(statement) ||
      ts.isClassDeclaration(statement) ||
      ts.isEnumDeclaration(statement)) &&
    statement.name
  ) {
    names.push(statement.name.text);
  }
  const modifiers = ts.canHaveModifiers(statement)
    ? (ts.getModifiers(statement) ?? [])
    : [];
  if (
    ts.isExportAssignment(statement) ||
    modifiers.some((modifier) => modifier.kind === ts.SyntaxKind.DefaultKeyword)
  ) {
    names.push("default");
  }
  return names;
}

type ModuleReader = {
  /** Source of a repository-relative module; undefined when there is none. */
  readonly read: (path: string) => string | undefined;
};

/** The test-suite module a relative specifier in `from` names, if any. */
function resolveModule(opts: {
  readonly reader: ModuleReader;
  readonly repoRoot: string;
  readonly from: string;
  readonly specifier: string;
}): string | null {
  if (!opts.specifier.startsWith(".")) {
    return null;
  }
  const target = resolve(
    dirname(resolve(opts.repoRoot, opts.from)),
    opts.specifier
  );
  for (const suffix of MODULE_SUFFIXES) {
    const path = relative(opts.repoRoot, `${target}${suffix}`)
      .split(sep)
      .join("/");
    if (
      path.endsWith(".ts") &&
      inTestSuite(path) &&
      opts.reader.read(path) !== undefined
    ) {
      return path;
    }
  }
  return null;
}

/** One module while its statements are read. */
type ModuleDraft = {
  readonly tree: ts.SourceFile;
  /** The test-suite module a specifier of this module names, if any. */
  readonly target: (specifier: string) => string | null;
  readonly os: OsNames;
  readonly declarations: Declaration[];
  readonly imports: Map<string, Binding>;
  readonly aliases: Map<string, string>;
  readonly reexports: Reexport[];
  readonly modules: Set<string>;
};

function bind(opts: {
  readonly draft: ModuleDraft;
  readonly local: string;
  readonly module: string | null;
  readonly name: string;
}): void {
  if (opts.module !== null) {
    opts.draft.imports.set(opts.local, {
      module: opts.module,
      name: opts.name,
    });
  }
}

function readNamedImports(opts: {
  readonly draft: ModuleDraft;
  readonly named: ts.NamedImportBindings;
  readonly module: string | null;
  readonly isOs: boolean;
}): void {
  const { draft, named, module, isOs } = opts;
  if (ts.isNamespaceImport(named)) {
    if (isOs) {
      draft.os.namespaces.add(named.name.text);
    }
    bind({ draft, local: named.name.text, module, name: "*" });
    return;
  }
  for (const element of named.elements) {
    if (element.isTypeOnly) {
      continue;
    }
    const imported = (element.propertyName ?? element.name).text;
    if (isOs && imported === "platform") {
      draft.os.platform.add(element.name.text);
    }
    bind({ draft, local: element.name.text, module, name: imported });
  }
}

function readImport(draft: ModuleDraft, statement: ts.ImportDeclaration): void {
  const clause = statement.importClause;
  if (!ts.isStringLiteral(statement.moduleSpecifier) || clause?.isTypeOnly) {
    return;
  }
  const specifier = statement.moduleSpecifier.text;
  const module = draft.target(specifier);
  if (module !== null) {
    draft.modules.add(module);
  }
  if (!clause) {
    return;
  }
  const isOs = OS_MODULES.has(specifier);
  if (clause.name) {
    if (isOs) {
      draft.os.namespaces.add(clause.name.text);
    }
    bind({ draft, local: clause.name.text, module, name: "default" });
  }
  if (clause.namedBindings) {
    readNamedImports({ draft, named: clause.namedBindings, module, isOs });
  }
}

/** Exported name to the name it stands for, of `export { a as b }`. */
function exportedNames(clause: ts.NamedExports): Map<string, string> {
  const names = new Map<string, string>();
  for (const element of clause.elements) {
    if (!element.isTypeOnly) {
      names.set(element.name.text, (element.propertyName ?? element.name).text);
    }
  }
  return names;
}

function readExport(draft: ModuleDraft, statement: ts.ExportDeclaration): void {
  if (statement.isTypeOnly) {
    return;
  }
  const clause = statement.exportClause;
  const names =
    clause && ts.isNamedExports(clause) ? exportedNames(clause) : null;
  const from = statement.moduleSpecifier;
  if (!(from && ts.isStringLiteral(from))) {
    for (const [exported, local] of names ?? []) {
      draft.aliases.set(exported, local);
    }
    return;
  }
  const module = draft.target(from.text);
  if (module === null) {
    return;
  }
  draft.modules.add(module);
  if (clause && ts.isNamespaceExport(clause)) {
    // `export * as ns from`: the name stands for the whole module.
    bind({ draft, local: clause.name.text, module, name: "*" });
    draft.aliases.set(clause.name.text, clause.name.text);
    return;
  }
  draft.reexports.push({ module, names });
}

/** The test-suite module an `import("x")` or `require("x")` call loads. */
function loadedModule(
  draft: ModuleDraft,
  call: ts.CallExpression
): string | null {
  const [argument] = call.arguments;
  const isLoad =
    call.expression.kind === ts.SyntaxKind.ImportKeyword ||
    (ts.isIdentifier(call.expression) && call.expression.text === "require");
  if (!(isLoad && argument && ts.isStringLiteralLike(argument))) {
    return null;
  }
  const module = draft.target(argument.text);
  if (module !== null) {
    draft.modules.add(module);
  }
  return module;
}

function lineOf(draft: ModuleDraft, node: ts.Node): number {
  return (
    draft.tree.getLineAndCharacterOfPosition(node.getStart(draft.tree)).line + 1
  );
}

/** Whether a statement walk stops at `node`: type-only code. */
function isTypeOnlyCode(node: ts.Node): boolean {
  return (
    ts.isTypeNode(node) ||
    ts.isInterfaceDeclaration(node) ||
    ts.isTypeAliasDeclaration(node)
  );
}

/** The import-time part of `statement`: its code outside deferred code. */
function eagerCode(
  draft: ModuleDraft,
  statement: ts.Statement
): EagerCode | null {
  const calls = new Set<string>();
  const loads: string[] = [];
  const reads: number[] = [];
  const visit = (node: ts.Node): void => {
    if (ts.isExpressionWithTypeArguments(node)) {
      visit(node.expression);
      return;
    }
    if (isTypeOnlyCode(node) || isDeferredCode(node)) {
      return;
    }
    if (isPlatformRead(node, draft.os)) {
      reads.push(lineOf(draft, node));
    }
    const callee = calledName(node);
    if (callee !== null) {
      calls.add(callee);
    }
    const loaded = ts.isCallExpression(node) ? loadedModule(draft, node) : null;
    if (loaded !== null) {
      loads.push(loaded);
    }
    ts.forEachChild(node, visit);
  };
  visit(statement);
  if (calls.size === 0 && loads.length === 0 && reads.length === 0) {
    return null;
  }
  return {
    calls,
    loads,
    read: reads.length > 0 ? Math.min(...reads) : null,
  };
}

function readStatement(draft: ModuleDraft, statement: ts.Statement): void {
  const references = new Set<string>();
  const loads: string[] = [];
  const reads: number[] = [];
  const entries: number[] = [];
  const visit = (node: ts.Node): void => {
    if (ts.isExpressionWithTypeArguments(node)) {
      // `extends Base` is code; its type arguments are not.
      visit(node.expression);
      return;
    }
    if (isTypeOnlyCode(node)) {
      return;
    }
    if (isPlatformRead(node, draft.os)) {
      reads.push(lineOf(draft, node));
    }
    if (isCliEntry(node)) {
      entries.push(lineOf(draft, node));
    }
    if (ts.isIdentifier(node) && !isNameOnly(node)) {
      references.add(node.text);
    }
    const loaded = ts.isCallExpression(node) ? loadedModule(draft, node) : null;
    if (loaded !== null) {
      loads.push(loaded);
    }
    ts.forEachChild(node, visit);
  };
  visit(statement);
  draft.declarations.push({
    names: declaredNames(statement),
    references,
    loads,
    read: reads.length > 0 ? Math.min(...reads) : null,
    entry: entries.length > 0 ? Math.min(...entries) : null,
    eager: eagerCode(draft, statement),
  });
}

function analyzeModule(opts: {
  readonly reader: ModuleReader;
  readonly repoRoot: string;
  readonly file: string;
  readonly source: string;
}): ModuleInfo {
  const draft: ModuleDraft = {
    tree: ts.createSourceFile(
      opts.file,
      opts.source,
      ts.ScriptTarget.Latest,
      true
    ),
    target: (specifier) =>
      resolveModule({
        reader: opts.reader,
        repoRoot: opts.repoRoot,
        from: opts.file,
        specifier,
      }),
    os: { namespaces: new Set(), platform: new Set() },
    declarations: [],
    imports: new Map(),
    aliases: new Map(),
    reexports: [],
    modules: new Set(),
  };
  // Imports first: a statement may use a name its import follows.
  for (const statement of draft.tree.statements) {
    if (ts.isImportDeclaration(statement)) {
      readImport(draft, statement);
    }
  }
  for (const statement of draft.tree.statements) {
    if (ts.isExportDeclaration(statement)) {
      readExport(draft, statement);
    } else if (!ts.isImportDeclaration(statement)) {
      readStatement(draft, statement);
    }
  }
  return {
    tree: draft.tree,
    declarations: draft.declarations,
    imports: draft.imports,
    aliases: draft.aliases,
    reexports: draft.reexports,
    modules: [...draft.modules].sort(),
  };
}

/**
 * Graph nodes. An edge `a -> b` reads "a's code may run b's code":
 *
 * - `file:<module>`: everything a test file runs.
 * - `init:<module>`: what importing the module runs.
 * - `all:<module>`: every declaration of the module (`import *`, `import()`).
 * - `export:<module>#<name>`: what the exported name stands for.
 * - `code:<module>#<index>`: one top-level statement.
 * - `code:<module>#eager<index>`: the import-time part of a named statement.
 */
type Graph = {
  /** Edges reversed: node to the nodes that may run it. */
  readonly callers: Map<string, string[]>;
  /** `code:` nodes that read the platform, with the line. */
  readonly reads: Map<string, number>;
  /** `code:` nodes that name the CLI entry point, with the line. */
  readonly entries: Map<string, number>;
  /** Module to the modules it re-exports whole (`export * from`). */
  readonly stars: Map<string, readonly string[]>;
};

function addEdge(graph: Graph, from: string, to: string): void {
  const callers = graph.callers.get(to);
  if (callers) {
    callers.push(from);
  } else {
    graph.callers.set(to, [from]);
  }
}

/** The node an imported name stands for. */
function boundNode(binding: Binding): string {
  return binding.name === "*"
    ? `all:${binding.module}`
    : `export:${binding.module}#${binding.name}`;
}

/** Resolves a name used inside one module to the node it stands for. */
function localNames(opts: {
  readonly file: string;
  readonly info: ModuleInfo;
}): (name: string) => string | null {
  const declared = new Map<string, number>();
  for (const [index, declaration] of opts.info.declarations.entries()) {
    for (const name of declaration.names) {
      declared.set(name, index);
    }
  }
  return (name) => {
    const index = declared.get(name);
    if (index !== undefined) {
      return `code:${opts.file}#${index}`;
    }
    const binding = opts.info.imports.get(name);
    return binding ? boundNode(binding) : null;
  };
}

/** Edges of one top-level statement: who runs it and what it may run. */
function addDeclaration(opts: {
  readonly graph: Graph;
  readonly file: string;
  readonly index: number;
  readonly declaration: Declaration;
  readonly local: (name: string) => string | null;
}): void {
  const { graph, file, declaration } = opts;
  const node = `code:${file}#${opts.index}`;
  if (declaration.read !== null) {
    graph.reads.set(node, declaration.read);
  }
  if (declaration.entry !== null) {
    graph.entries.set(node, declaration.entry);
  }
  addEdge(graph, `all:${file}`, node);
  if (declaration.names.length === 0) {
    addEdge(graph, `init:${file}`, node);
  }
  for (const name of declaration.names) {
    addEdge(graph, `export:${file}#${name}`, node);
  }
  for (const reference of declaration.references) {
    const target = opts.local(reference);
    if (target !== null && target !== node) {
      addEdge(graph, node, target);
    }
  }
  for (const module of declaration.loads) {
    addEdge(graph, node, `all:${module}`);
  }
  addEagerCode(opts);
}

/**
 * A named statement's import-time part runs for every importer of the
 * module, whichever name it imports: `const x = f(process.platform)` reads
 * the platform on import. Unnamed statements are already wholly `init:`.
 */
function addEagerCode(opts: {
  readonly graph: Graph;
  readonly file: string;
  readonly index: number;
  readonly declaration: Declaration;
  readonly local: (name: string) => string | null;
}): void {
  const { graph, file, declaration } = opts;
  const eager = declaration.eager;
  if (declaration.names.length === 0 || eager === null) {
    return;
  }
  const node = `code:${file}#eager${opts.index}`;
  if (eager.read !== null) {
    graph.reads.set(node, eager.read);
  }
  addEdge(graph, `init:${file}`, node);
  for (const call of eager.calls) {
    const target = opts.local(call);
    if (target !== null && target !== `code:${file}#${opts.index}`) {
      addEdge(graph, node, target);
    }
  }
  for (const module of eager.loads) {
    addEdge(graph, node, `all:${module}`);
  }
}

/** Edges of `export { a as b }` and `export ... from` statements. */
function addExports(opts: {
  readonly graph: Graph;
  readonly file: string;
  readonly info: ModuleInfo;
  readonly local: (name: string) => string | null;
}): void {
  const { graph, file, info } = opts;
  for (const [exported, name] of info.aliases) {
    const target = opts.local(name);
    if (target !== null) {
      addEdge(graph, `export:${file}#${exported}`, target);
    }
  }
  const stars: string[] = [];
  for (const reexport of info.reexports) {
    if (reexport.names === null) {
      addEdge(graph, `all:${file}`, `all:${reexport.module}`);
      stars.push(reexport.module);
      continue;
    }
    for (const [exported, name] of reexport.names) {
      const target = `export:${reexport.module}#${name}`;
      addEdge(graph, `export:${file}#${exported}`, target);
      addEdge(graph, `all:${file}`, target);
    }
  }
  graph.stars.set(file, stars);
}

function addModule(opts: {
  readonly graph: Graph;
  readonly file: string;
  readonly info: ModuleInfo;
}): void {
  const { graph, file, info } = opts;
  const local = localNames({ file, info });
  for (const module of info.modules) {
    addEdge(graph, `init:${file}`, `init:${module}`);
  }
  for (const [index, declaration] of info.declarations.entries()) {
    addDeclaration({ graph, file, index, declaration, local });
  }
  addExports({ graph, file, info, local });
  for (const binding of info.imports.values()) {
    addEdge(graph, `file:${file}`, boundNode(binding));
  }
  addEdge(graph, `file:${file}`, `all:${file}`);
  addEdge(graph, `file:${file}`, `init:${file}`);
}

const EXPORT_NODE = /^export:(.+)#(.+)$/;
const CODE_NODE = /^code:(.+)#(?:eager)?\d+$/;

/**
 * `export * from` forwards every name the module does not declare itself.
 * For each exported name something uses, add the edge to the same name in
 * the modules re-exported whole, and so on down the chain.
 */
function resolveStarExports(graph: Graph): void {
  const pending = [...graph.callers.keys()].filter((node) =>
    EXPORT_NODE.test(node)
  );
  const seen = new Set(pending);
  while (pending.length > 0) {
    const node = pending.pop() as string;
    const match = EXPORT_NODE.exec(node);
    if (!(match?.[1] && match[2])) {
      continue;
    }
    for (const module of graph.stars.get(match[1]) ?? []) {
      const forwarded = `export:${module}#${match[2]}`;
      addEdge(graph, node, forwarded);
      if (!seen.has(forwarded)) {
        seen.add(forwarded);
        pending.push(forwarded);
      }
    }
  }
}

/** The exported name a node stands for, for the `through` trail. */
function trailName(node: string): string | null {
  const match = EXPORT_NODE.exec(node);
  return match ? `${match[2]} (${match[1]})` : null;
}

/**
 * Walks back from every marked statement. Each node that may run one maps to
 * the next node on a shortest way there; a marked statement maps to null.
 */
function waysToMarked(opts: {
  readonly graph: Graph;
  readonly marked: ReadonlyMap<string, number>;
}): Map<string, string | null> {
  const next = new Map<string, string | null>();
  let frontier = [...opts.marked.keys()].sort();
  for (const node of frontier) {
    next.set(node, null);
  }
  while (frontier.length > 0) {
    const reached: string[] = [];
    for (const node of frontier) {
      for (const caller of opts.graph.callers.get(node) ?? []) {
        if (!next.has(caller)) {
          next.set(caller, node);
          reached.push(caller);
        }
      }
    }
    frontier = reached.sort();
  }
  return next;
}

/**
 * For each test file that reaches one of the `marked` statements, the nearest
 * one, with the exported names passed on the way.
 */
function reach(opts: {
  readonly graph: Graph;
  readonly marked: ReadonlyMap<string, number>;
  readonly files: readonly string[];
}): Map<string, CodePlace> {
  const next = waysToMarked(opts);
  const found = new Map<string, CodePlace>();
  for (const file of opts.files) {
    const through: string[] = [];
    let last: string | null = null;
    for (let node = next.get(`file:${file}`); node; node = next.get(node)) {
      const name = trailName(node);
      if (name !== null) {
        through.push(name);
      }
      last = node;
    }
    if (last !== null) {
      found.set(file, {
        file: CODE_NODE.exec(last)?.[1] ?? file,
        line: opts.marked.get(last) ?? 0,
        through,
      });
    }
  }
  return found;
}

const LINK_NAMES = new Set([
  "symlink",
  "symlinkSync",
  "readlink",
  "readlinkSync",
  "lstat",
  "lstatSync",
  "realpath",
  "realpathSync",
  "isSymbolicLink",
  "link",
  "linkSync",
]);
const MODE_NAMES = new Set([
  "chmod",
  "chmodSync",
  "fchmod",
  "fchmodSync",
  "umask",
]);
/** Calls whose result is a path. */
const PATH_CALLS = new Set([
  "join",
  "resolve",
  "dirname",
  "relative",
  "realpath",
  "realpathSync",
  "tmpdir",
  "mkdtemp",
  "mkdtempSync",
  "cwd",
]);
/** Property names that hold a path in the test fixtures. */
const PATH_PROPERTIES = new Set([
  "root",
  "dir",
  "cwd",
  "home",
  "path",
  "projectRoot",
  "repoRoot",
  "worktree",
  "configPath",
]);

function calleeName(call: ts.CallExpression): string | null {
  const callee = call.expression;
  if (ts.isIdentifier(callee)) {
    return callee.text;
  }
  return ts.isPropertyAccessExpression(callee) ? callee.name.text : null;
}

/** Whether `node` contains a path: a path call, a path property, a path name. */
function holdsPath(node: ts.Node, paths: ReadonlySet<string>): boolean {
  let found = false;
  const visit = (inner: ts.Node): void => {
    if (found || ts.isTypeNode(inner)) {
      return;
    }
    if (ts.isCallExpression(inner)) {
      found = PATH_CALLS.has(calleeName(inner) ?? "");
    } else if (ts.isPropertyAccessExpression(inner)) {
      found = PATH_PROPERTIES.has(inner.name.text);
    } else if (ts.isIdentifier(inner)) {
      found = paths.has(inner.text) && !isNameOnly(inner);
    }
    if (!found) {
      ts.forEachChild(inner, visit);
    }
  };
  visit(node);
  return found;
}

/** The local names of `tree` that hold a path, by what they are set from. */
function pathNames(tree: ts.SourceFile): Set<string> {
  const paths = new Set<string>();
  const assigned: { readonly name: string; readonly from: ts.Expression }[] =
    [];
  const visit = (node: ts.Node): void => {
    if (ts.isVariableDeclaration(node) && node.initializer) {
      if (ts.isIdentifier(node.name)) {
        assigned.push({ name: node.name.text, from: node.initializer });
      } else if (ts.isObjectBindingPattern(node.name)) {
        for (const element of node.name.elements) {
          const property = element.propertyName ?? element.name;
          if (
            ts.isIdentifier(element.name) &&
            ts.isIdentifier(property) &&
            PATH_PROPERTIES.has(property.text)
          ) {
            paths.add(element.name.text);
          }
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(tree);
  for (let grew = true; grew; ) {
    grew = false;
    for (const { name, from } of assigned) {
      if (!paths.has(name) && holdsPath(from, paths)) {
        paths.add(name);
        grew = true;
      }
    }
  }
  return paths;
}

/** Whether `node` is `expect(...)` or a chain on it (`.not`, `.resolves`). */
function isExpectation(node: ts.Expression): boolean {
  if (ts.isCallExpression(node)) {
    return ts.isIdentifier(node.expression)
      ? node.expression.text === "expect"
      : isExpectation(node.expression);
  }
  return ts.isPropertyAccessExpression(node) && isExpectation(node.expression);
}

/**
 * The first place where the code of a test file asserts on the filesystem,
 * by three coarse signs, in this order:
 *
 * - `link`: it uses a link or real-path call (`symlink`, `readlink`, `lstat`,
 *   `realpath`, `isSymbolicLink`, `link`).
 * - `mode`: it uses `chmod` or `umask`, writes a numeric `mode`, or compares
 *   a `.mode` with a number.
 * - `path`: it passes a path to an `expect` matcher: a value built with
 *   `join`, `resolve`, `tmpdir`, `mkdtemp` and the like, a fixture property
 *   such as `.root` or `.cwd`, or a local name set from one of those.
 *
 * A file that only checks whether something exists with `lstat` counts. Case
 * differences cannot be read from code; such a file needs `macos_stated`.
 */
export function pathAssertion(tree: ts.SourceFile): PathAssertion | null {
  const found: PathAssertion[] = [];
  const paths = pathNames(tree);
  const lineOf = (node: ts.Node): number =>
    tree.getLineAndCharacterOfPosition(node.getStart(tree)).line + 1;
  const numericMode = (node: ts.Node): boolean =>
    (ts.isPropertyAssignment(node) &&
      ts.isIdentifier(node.name) &&
      node.name.text === "mode" &&
      ts.isNumericLiteral(node.initializer)) ||
    (ts.isPropertyAccessExpression(node) &&
      node.name.text === "mode" &&
      ts.isBinaryExpression(node.parent) &&
      (ts.isNumericLiteral(node.parent.left) ||
        ts.isNumericLiteral(node.parent.right)));
  const visit = (node: ts.Node): void => {
    if (ts.isTypeNode(node)) {
      return;
    }
    if (ts.isIdentifier(node) && LINK_NAMES.has(node.text)) {
      found.push({ kind: "link", name: node.text, line: lineOf(node) });
    } else if (ts.isIdentifier(node) && MODE_NAMES.has(node.text)) {
      found.push({ kind: "mode", name: node.text, line: lineOf(node) });
    } else if (numericMode(node)) {
      found.push({ kind: "mode", name: "mode", line: lineOf(node) });
    } else if (
      ts.isCallExpression(node) &&
      ts.isPropertyAccessExpression(node.expression) &&
      isExpectation(node.expression.expression) &&
      node.arguments.some((argument) => holdsPath(argument, paths))
    ) {
      found.push({
        kind: "path",
        name: node.expression.name.text,
        line: lineOf(node),
      });
    }
    ts.forEachChild(node, visit);
  };
  for (const statement of tree.statements) {
    if (!ts.isImportDeclaration(statement)) {
      visit(statement);
    }
  }
  const order = { link: 0, mode: 1, path: 2 } as const;
  found.sort((a, b) => order[a.kind] - order[b.kind] || a.line - b.line);
  return found[0] ?? null;
}

/**
 * What the code of each of `files` says about its pool. A file with nothing
 * to say has no entry. Reads test-suite modules only; executes nothing.
 */
export function scanTestPoolSignals(opts: {
  readonly repoRoot: string;
  readonly files: readonly string[];
  /** Test seam: module sources by repository-relative path, not the disk. */
  readonly sources?: Readonly<Record<string, string>>;
}): Map<string, TestPoolSignals> {
  const cache = new Map<string, string | undefined>();
  const reader: ModuleReader = {
    read(path) {
      if (opts.sources) {
        return Object.hasOwn(opts.sources, path)
          ? opts.sources[path]
          : undefined;
      }
      if (!cache.has(path)) {
        const absolute = resolve(opts.repoRoot, path);
        cache.set(
          path,
          existsSync(absolute) ? readFileSync(absolute, "utf8") : undefined
        );
      }
      return cache.get(path);
    },
  };
  const graph: Graph = {
    callers: new Map(),
    reads: new Map(),
    entries: new Map(),
    stars: new Map(),
  };
  const files = [...opts.files].sort();
  const tests = new Set(files);
  const assertions = new Map<string, PathAssertion>();
  const seen = new Set<string>();
  const queue = [...files];
  while (queue.length > 0) {
    const file = queue.pop() as string;
    const source = seen.has(file) ? undefined : reader.read(file);
    seen.add(file);
    if (source === undefined) {
      continue;
    }
    const info = analyzeModule({
      reader,
      repoRoot: opts.repoRoot,
      file,
      source,
    });
    addModule({ graph, file, info });
    queue.push(...info.modules);
    const assertion = tests.has(file) ? pathAssertion(info.tree) : null;
    if (assertion) {
      assertions.set(file, assertion);
    }
  }
  resolveStarExports(graph);
  const platform = reach({ graph, marked: graph.reads, files });
  const cli = reach({ graph, marked: graph.entries, files });
  const signals = new Map<string, TestPoolSignals>();
  for (const file of files) {
    const found: TestPoolSignals = {
      platform: platform.get(file) ?? null,
      cli: cli.get(file) ?? null,
      assertion: assertions.get(file) ?? null,
    };
    if (found.platform || found.cli || found.assertion) {
      signals.set(file, found);
    }
  }
  return signals;
}

/** `file:line` of a place, with the imported names that lead to it. */
export function describeCodePlace(place: CodePlace): string {
  const where = `${place.file}:${place.line}`;
  return place.through.length === 0
    ? where
    : `${where}, reached through ${place.through.join(" -> ")}`;
}

/** Why the code keeps a file on macOS, as one sentence part. */
function describeSignals(signals: TestPoolSignals): string {
  if (signals.platform) {
    return `reads the host platform (${describeCodePlace(signals.platform)})`;
  }
  if (signals.cli && signals.assertion) {
    const { kind, name, line } = signals.assertion;
    const what =
      kind === "path"
        ? `passes a path to an expect matcher (${name}, line ${line})`
        : `uses ${name} (line ${line})`;
    return `starts the CLI (${describeCodePlace(signals.cli)}) and ${what}; CLI tests that assert on paths, links or modes have found Mac-only failures`;
  }
  return "has no reason in its code to run on macOS";
}

const LISTED_PARTS: ReadonlySet<TestPoolTablePart> = new Set([
  "macos_platform",
  "macos_cli_paths",
  "macos_unreviewed",
  "linux_unreviewed",
]);

/** The line of the table that names `path` in `part`, as checked in. */
function tableLine(opts: {
  readonly part: TestPoolTablePart;
  readonly path: string;
  readonly reason: string;
}): string {
  return LISTED_PARTS.has(opts.part)
    ? `    "${opts.path}",`
    : `    "${opts.path}": ${JSON.stringify(opts.reason)},`;
}

function removeLine(opts: {
  readonly table: TestPoolTable;
  readonly part: TestPoolTablePart;
  readonly path: string;
  readonly effect?: string;
}): string {
  const reason =
    opts.part === "macos_stated" || opts.part === "linux_stated"
      ? (opts.table[opts.part][opts.path] ?? "")
      : "";
  return [
    `  Remove this line from "${opts.part}" in ${TEST_POOL_TABLE_PATH}${opts.effect ?? ""}:`,
    tableLine({ part: opts.part, path: opts.path, reason }),
  ].join("\n");
}

function addLine(opts: {
  readonly part: TestPoolTablePart;
  readonly path: string;
  readonly reason?: string;
  readonly lead?: string;
}): string {
  return [
    `  ${opts.lead ?? "Add this line to"} "${opts.part}" in ${TEST_POOL_TABLE_PATH}:`,
    tableLine({ part: opts.part, path: opts.path, reason: opts.reason ?? "" }),
  ].join("\n");
}

/** What is wrong with the entry of one file, or null. */
function fileProblem(opts: {
  readonly table: TestPoolTable;
  readonly path: string;
  readonly part: TestPoolTablePart | undefined;
  readonly signals: TestPoolSignals | undefined;
}): string | null {
  const { table, path, part, signals } = opts;
  const scanned = scannedPoolPart(signals);
  const onLinux = part === "linux_stated" || part === "linux_unreviewed";
  if (scanned === part || (scanned && onLinux)) {
    return null;
  }
  if (scanned && signals) {
    const why = describeSignals(signals);
    if (part === undefined) {
      return [
        `${path} ${why}. It is in no pool list, and without an entry it would run on Linux only.`,
        addLine({ part: scanned, path }),
        addLine({
          part: "linux_stated",
          path,
          reason: "<why it does not need macOS>",
          lead: "If Linux is enough for it, add this line instead to",
        }),
      ].join("\n");
    }
    return [
      `${path} is in "${part}", but it ${why}. Such a file is listed in "${scanned}".`,
      removeLine({ table, part, path }),
      addLine({ part: scanned, path }),
    ].join("\n");
  }
  if (part === "macos_platform" || part === "macos_cli_paths") {
    const lost =
      part === "macos_platform"
        ? "no code it runs reads the host platform"
        : "it no longer both starts the CLI and asserts on a path, a link or a mode";
    return [
      `${path} is in "${part}", but ${lost}.`,
      removeLine({
        table,
        part,
        path,
        effect: "; the file then runs in the Linux pool",
      }),
      addLine({
        part: "macos_stated",
        path,
        reason: "<why it needs macOS>",
        lead: "If it still needs macOS, add this line instead to",
      }),
    ].join("\n");
  }
  if (onLinux) {
    return [
      `${path} is in "${part}", but nothing in its code would keep it on macOS. Such a file runs in the Linux pool without an entry.`,
      removeLine({ table, part, path }),
    ].join("\n");
  }
  return null;
}

/**
 * What is wrong between the pool table and the code, one message for each
 * file, each with the exact line to add or remove. Empty when they agree.
 *
 * A file the code keeps on macOS (see the module comment) must be in the
 * part {@link scannedPoolPart} names, or in `linux_stated` with a reason (or
 * `linux_unreviewed`), or in `bothFiles`: it never falls to the Linux pool by
 * having no entry. Those parts name only such files.
 */
export function checkTestPoolTable(opts: {
  readonly table: TestPoolTable;
  /** Every test file of the tree. */
  readonly files: readonly string[];
  readonly signals: ReadonlyMap<string, TestPoolSignals>;
  /** Files run in both pools, which the table does not name. */
  readonly bothFiles: Readonly<Record<string, string>>;
}): string[] {
  const { table } = opts;
  const files = new Set(opts.files);
  const problems: string[] = [];
  const partOf = new Map<string, TestPoolTablePart>();
  for (const part of TEST_POOL_TABLE_PARTS) {
    for (const path of testPoolTablePaths({ table, part })) {
      if (!files.has(path)) {
        problems.push(
          [
            `${path} is in "${part}" but is not a test file of this tree.`,
            removeLine({ table, part, path }),
          ].join("\n")
        );
      } else if (Object.hasOwn(opts.bothFiles, path)) {
        problems.push(
          [
            `${path} is in "${part}" and in BOTH_POOL_FILES (scripts/test-shard-plan.ts), which already runs it on both hosts.`,
            removeLine({ table, part, path }),
          ].join("\n")
        );
      } else {
        partOf.set(path, part);
      }
    }
  }
  for (const path of [...files].sort()) {
    const problem = Object.hasOwn(opts.bothFiles, path)
      ? null
      : fileProblem({
          table,
          path,
          part: partOf.get(path),
          signals: opts.signals.get(path),
        });
    if (problem !== null) {
      problems.push(problem);
    }
  }
  return problems;
}

function withoutPaths<T>(
  entries: Readonly<Record<string, T>>,
  drop: (path: string) => boolean
): Record<string, T> {
  return Object.fromEntries(
    Object.entries(entries).filter(([path]) => !drop(path))
  );
}

/**
 * The table brought in line with the code: the scanned parts become exactly
 * the files the code keeps on macOS (apart from the Linux parts and
 * `bothFiles`), and entries the check would refuse are dropped. Reasons are
 * kept.
 */
export function alignTestPoolTable(opts: {
  readonly table: TestPoolTable;
  readonly files: readonly string[];
  readonly signals: ReadonlyMap<string, TestPoolSignals>;
  readonly bothFiles: Readonly<Record<string, string>>;
}): TestPoolTable {
  const files = new Set(opts.files);
  const scanned = (path: string) => scannedPoolPart(opts.signals.get(path));
  const gone = (path: string): boolean =>
    !files.has(path) || Object.hasOwn(opts.bothFiles, path);
  const unscanned = (path: string): boolean =>
    gone(path) || scanned(path) === null;
  const linuxStated = withoutPaths(opts.table.linux_stated, unscanned);
  const linuxUnreviewed = opts.table.linux_unreviewed.filter(
    (path) => !unscanned(path)
  );
  const onLinux = new Set([...Object.keys(linuxStated), ...linuxUnreviewed]);
  const inPart = (part: "macos_platform" | "macos_cli_paths"): string[] =>
    [...files]
      .filter(
        (path) => scanned(path) === part && !(gone(path) || onLinux.has(path))
      )
      .sort();
  const listedElsewhere = (path: string): boolean =>
    gone(path) || scanned(path) !== null;
  return {
    macos_platform: inPart("macos_platform"),
    macos_cli_paths: inPart("macos_cli_paths"),
    macos_stated: withoutPaths(opts.table.macos_stated, listedElsewhere),
    linux_stated: linuxStated,
    macos_unreviewed: opts.table.macos_unreviewed.filter(
      (path) => !listedElsewhere(path)
    ),
    linux_unreviewed: linuxUnreviewed,
  };
}

async function main(args: readonly string[]): Promise<number> {
  const write = args.length === 1 && args[0] === "--write";
  if (args.length > 0 && !write) {
    console.error("usage: bun scripts/test-pool-scan.ts [--write]");
    return 2;
  }
  const repoRoot = resolve(import.meta.dir, "..");
  const tablePath = resolve(repoRoot, TEST_POOL_TABLE_PATH);
  const files = listGitTestFiles({ repoRoot });
  const signals = scanTestPoolSignals({ repoRoot, files });
  const inputs = { files, signals, bothFiles: BOTH_POOL_FILES };
  let table = parseTestPoolTable(await Bun.file(tablePath).text());
  if (write) {
    const before = checkTestPoolTable({ table, ...inputs });
    table = alignTestPoolTable({ table, ...inputs });
    await Bun.write(tablePath, formatTestPoolTable(table));
    console.log(
      `test pools: wrote ${TEST_POOL_TABLE_PATH}; ${before.length} file(s) did not match the code.`
    );
  }
  const problems = checkTestPoolTable({ table, ...inputs });
  if (problems.length > 0) {
    console.error(problems.join("\n\n"));
    return 1;
  }
  console.log(
    `test pools: ${TEST_POOL_TABLE_PATH} matches the code of ${files.length} test files.`
  );
  return 0;
}

if (import.meta.main) {
  process.exitCode = await main(process.argv.slice(2));
}

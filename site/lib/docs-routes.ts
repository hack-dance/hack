export const docsVersionPattern = /^v\d/;

/** Unversioned routes from before the site had versions. */
export const legacyDocsRoutes: ReadonlyMap<string, string> = new Map([
  ["guides/v5-dogfooding", "getting-started"],
  ["guides/getting-started", "getting-started"],
  ["agent-guidance", "agent-handoff"],
]);

/** v5 pages that moved or merged into another page. */
export const movedV5DocsRoutes: ReadonlyMap<string, string> = new Map([
  ["recipes", "recipes/overview"],
  // The long upgrade checklist merged into the single upgrade guide.
  ["guides/upgrade-from-v4", "upgrade"],
  ["guides/native-candidate", "native/full-reference"],
  ["guides/candidate-install", "native/install"],
  ["reference/native-authored-commands", "native/authored-commands"],
  ["reference/native-config-import", "native/config-import"],
]);

export function resolveDocsAlias(
  path: string,
  aliases: ReadonlyMap<string, string>
): string | undefined {
  return aliases.get(path);
}

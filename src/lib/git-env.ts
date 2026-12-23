/** Drop caller overrides when Git must inspect the selected checkout. */
export function inheritedGitEnvKeys(): string[] {
  return Object.keys(process.env).filter((key) =>
    key.toUpperCase().startsWith("GIT_")
  );
}

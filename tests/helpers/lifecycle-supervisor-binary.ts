import { resolve } from "node:path";

/** Qualification requires an executable. Local suites can omit an unbuilt supervisor. */
export function lifecycleSupervisorTestBinary(): string | null {
  const configured = process.env.HACK_TEST_SUPERVISOR_BINARY;
  const path = resolve(
    configured ??
      ".hack-local/target/lifecycle-integration/debug/hack-lifecycle-supervisor"
  );
  const executable = Bun.which(path);
  if (
    !executable &&
    (configured !== undefined ||
      process.env.HACK_TEST_REQUIRE_SUPERVISOR === "1")
  ) {
    throw new Error(
      `Required lifecycle supervisor is missing or not executable: ${path}`
    );
  }
  return executable;
}

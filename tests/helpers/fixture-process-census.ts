// Darwin ps only uses KERN_PROC_PID for a single PID. A comma-separated
// list still sizes and reads the entire host process table. Query each fixture
// PID, including reaped children. Only ps's empty no-match (exit 1) is absence.
const singlePidQueries = `
format=$1
shift
for pid do
  row=$(/bin/ps -ww -p "$pid" -o "$format" 2>&1)
  status=$?
  if [ "$status" -eq 0 ] && [ -n "$row" ]; then
    printf '%s\\n' "$row"
  elif [ "$status" -ne 1 ] || [ -n "$row" ]; then
    exit 2
  fi
done
`;

/**
 * Scope read-only incarnation observations to the fixture's processes. Real ps,
 * getsid, boot and image checks remain in use; unrelated host process churn is
 * covered separately by native-authored-process-incarnation.test.ts.
 * The caller must include every process whose presence it asserts, even after
 * that process exits, and restore the wrapper before releasing the fixture.
 */
export function installFixtureProcessCensus(
  pids: () => readonly number[],
  options?: { readonly queryEachPid: boolean }
): () => void {
  const spawn = Bun.spawn;
  // Bun.spawn has array and options-object overloads. Preserve both unchanged
  // except for the exact host-wide ps probe used by the incarnation reader.
  const scoped = ((...args: unknown[]) => {
    const command = args[0];
    if (
      Array.isArray(command) &&
      command[0] === "/bin/ps" &&
      command[1] === "-Aww"
    ) {
      const selected = pids();
      if (
        selected.length === 0 ||
        selected.some((pid) => !Number.isSafeInteger(pid) || pid < 1)
      ) {
        throw new Error("Fixture census requires positive owned PIDs.");
      }
      args[0] = options?.queryEachPid
        ? [
            "/bin/sh",
            "-c",
            singlePidQueries,
            "fixture-ps",
            command[3],
            ...new Set(selected.map(String)),
          ]
        : ["/bin/ps", "-ww", "-p", selected.join(","), ...command.slice(2)];
    }
    return Reflect.apply(spawn, Bun, args);
  }) as typeof Bun.spawn;
  Bun.spawn = scoped;
  return () => {
    Bun.spawn = spawn;
  };
}

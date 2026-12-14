import { publishRelease } from "../../src/lib/release-install.ts";

const [release, binary, assets, phase, version] = Bun.argv.slice(2);
if (
  !(
    release &&
    binary &&
    assets &&
    version &&
    [
      "assets-displaced",
      "assets-published",
      "compiler-published",
      "supervisor-published",
      "rollback-assets-removed",
    ].includes(phase ?? "")
  )
) {
  throw new Error("Missing publication fixture arguments.");
}
await publishRelease({
  version,
  extractedReleaseDir: release,
  binaryPath: binary,
  assetsDir: assets,
  checkpoint: (point) => {
    if (phase === "rollback-assets-removed" && point === "compiler-published") {
      throw new Error("fixture fault triggering rollback");
    }
    if (point === phase) {
      process.kill(process.pid, "SIGKILL");
    }
  },
});
throw new Error(
  "Publication fixture failed to reach its hard-kill checkpoint."
);

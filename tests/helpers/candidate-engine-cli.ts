import { join } from "node:path";
import { runCli } from "../../packages/cli/index.ts";
import { resolveDefaultDomain } from "../../src/lib/default-domain.ts";
import { exitWhenDone } from "../../src/lib/process-exit.ts";

// Bundle fixture entrypoint. Observe the committed home after the real command
// handler, independently of the public JSON (which omits filesystem paths).
const root = process.env.HOME;
if (!(root && (await Bun.file(join(root, "fixture")).exists()))) {
  throw new Error("Missing fixture home");
}
const code = await runCli(Bun.argv.slice(2));
if (Bun.argv.includes("mcp")) {
  // Keep stdio alive. The tool's CLI child records its own engine below.
  await exitWhenDone(code);
}
await Bun.write(
  join(root, "outcome"),
  JSON.stringify({
    backend: process.env.HACK_RUNTIME_BACKEND,
    caller: process.env.HACK_HOME === join(root, "caller"),
    owner:
      process.env.HACK_HOME ===
      join(root, "channel/versions/5.0.0-next.1/cli-home"),
    native:
      process.env.HACK_NATIVE_HOME ===
      join(root, "channel/versions/5.0.0-next.1/native-home"),
    direct:
      process.env.HACK_NATIVE_HOME === join(root, "caller/native-runtime"),
    global: process.env.HACK_GLOBAL_CONFIG_PATH === join(root, "settings.json"),
    privateDomain: (await resolveDefaultDomain()) === "private.example",
    clean: !(process.env.HACK_NATIVE_BINARY || process.env.HACK_NATIVE_HOME),
    pending: Object.keys(process.env).some((key) =>
      [
        "HACK_CANDIDATE_DEFAULT",
        "HACK_CANDIDATE_NATIVE_HOME",
        "HACK_CANDIDATE_CLI_HOME",
      ].includes(key)
    ),
  })
);
process.exit(code);

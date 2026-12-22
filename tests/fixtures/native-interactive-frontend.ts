import {
  nativeInteractiveExec,
  nativeInteractiveRequested,
} from "../../src/backends/native-interactive-exec.ts";
import { setNoInteractiveFlag } from "../../src/lib/interactivity.ts";

const [root, mode] = process.argv.slice(2);
if (!(root && mode)) {
  throw new Error("fixture arguments");
}
if (mode.startsWith("selection-")) {
  setNoInteractiveFlag({ enabled: mode === "selection-flag" });
  await Bun.write(
    `${root}/selection.json`,
    JSON.stringify(nativeInteractiveRequested())
  );
  process.exit(0);
}
process.exitCode = await nativeInteractiveExec({
  runtime: { binary: `${root}/runtime`, home: root },
  projectRoot: root,
  branch: "topic",
  run: "a".repeat(32),
  owner: "b".repeat(32),
  plan: "c".repeat(64),
  namespace: "d".repeat(64),
  service: "web",
  command: [mode],
  // HACK-2742: `native-*` modes are an authored project's interactive exec.
  native: mode.startsWith("native-"),
  payload: new TextEncoder().encode("synthetic-private-envelope-canary"),
});

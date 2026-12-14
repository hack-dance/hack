import { CLI_SPEC } from "../../src/cli/spec.ts";
import {
  handleInit,
  type InitInteractiveIo,
} from "../../src/commands/project.ts";
import { renderNativeProjectConfigJson } from "../../src/init/native-config.ts";

/**
 * Child-process entry for the interactive `hack init` path with scripted
 * terminal seams. The TTY check passes and every prompt takes its default:
 * a fresh repo gets `.hack/` scaffolded (with a fixed scaffold in place of the
 * service wizard), and in Compose mode an existing `.hack/` is kept because
 * the overwrite confirm defaults to "no". No agent files are exported. Spawn
 * it with `privateCliEnv` and a PATH without agent CLIs, so the interactive
 * handoff prints its copy-paste fallback instead of launching.
 *
 * Usage: bun tests/helpers/interactive-init-runner.ts <repo> <claude|codex|none> [compose|overwrite|native]
 *
 * `none` runs without `--with`. Omitting the mode runs plain `hack init`
 * (native format); `native` passes `--native` explicitly. `compose` passes
 * `--compose` (legacy Compose layout). `overwrite` passes `--compose` and
 * answers "yes" to the "Overwrite scaffold files?" confirm for an existing
 * `.hack/`.
 */

const [repo, withArg, modeArg] = process.argv.slice(2);
if (
  !(repo && withArg) ||
  (modeArg !== undefined &&
    modeArg !== "compose" &&
    modeArg !== "overwrite" &&
    modeArg !== "native")
) {
  throw new Error(
    "usage: interactive-init-runner.ts <repo> <claude|codex|none> [compose|overwrite|native]"
  );
}
const withValue = withArg === "none" ? undefined : withArg;
const overwrite = modeArg === "overwrite";
const compose = modeArg === "compose" || overwrite;
const native = modeArg === "native";

const io: InitInteractiveIo = {
  canPrompt: () => true,
  text: async ({ initialValue }) => initialValue,
  confirm: async ({ message, initialValue }) =>
    overwrite && message.endsWith("Overwrite scaffold files?")
      ? true
      : initialValue,
  // The service wizard is out of scope here; a fixed scaffold keeps it inert.
  composeWizard: async ({ input }) => {
    if (compose) {
      if (input.format !== "compose") {
        throw new Error(
          "init --compose must ask the wizard for the Compose file"
        );
      }
      return `name: ${input.projectSlug}\nservices: {}\n`;
    }
    if (input.format !== "native") {
      throw new Error("init must ask the wizard for the native file");
    }
    return renderNativeProjectConfigJson({
      name: input.projectSlug,
      devHost: input.devHost,
      oauth: input.oauth,
      backend: input.backend,
      services: [
        {
          name: "app",
          role: "http",
          port: 3000,
          subdomain: "",
          workingDir: "/app",
          command: "bun run dev",
        },
      ],
    });
  },
  agentPrompts: {
    note: () => undefined,
  },
};

type InitInput = Parameters<typeof handleInit>[0];

const args = {
  options: {
    path: repo,
    manual: false,
    auto: false,
    name: undefined,
    devHost: undefined,
    oauth: false,
    oauthTld: undefined,
    noDiscovery: false,
    compose,
    native,
    with: withValue,
  },
  positionals: {},
  raw: {
    argv: [
      "init",
      "--path",
      repo,
      ...(compose ? ["--compose"] : []),
      ...(native ? ["--native"] : []),
      ...(withValue === undefined ? [] : ["--with", withValue]),
    ],
    positionals: [],
  },
} as unknown as InitInput["args"];

process.exitCode = await handleInit({
  ctx: { cwd: repo, cli: CLI_SPEC },
  args,
  io,
});

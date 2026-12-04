import { dirname } from "node:path";
import { OMITTED_ENCRYPTED_PLACEHOLDER } from "./project-env-config.ts";
import { exec } from "./shell.ts";

/** A rendered Compose model is a few KiB; this leaves room for large ones. */
const MODEL_BYTES = 4 * 1024 * 1024;
const PROBE_TIMEOUT_MS = 20_000;

/**
 * Whether the project's own Compose model uses a value Hack left undecrypted
 * (HACK-2939). Compose renders the model (`docker compose config`) with the
 * same env, applying its own rules: `extends` and `include`, the `.env` file
 * and `COMPOSE_*` settings, YAML escapes, `$$` escapes, and the project name.
 * If the placeholder appears anywhere in the result, or Compose cannot render
 * the model with it, a keyless `down` or `logs` could act on the wrong
 * project or fail, so the key stays required.
 *
 * - `clean`: the model renders and never contains the placeholder.
 * - `uses`: it contains the placeholder, or Compose rejected it because of it.
 * - `unknown`: Compose could not render it for another reason.
 *
 * Only the user's Compose file is rendered: Hack's own generated override
 * receives the placeholder by design and is plain string values.
 */
export async function composeModelUsesOmittedValues(opts: {
  readonly composeFile: string;
  readonly env: Readonly<Record<string, string>>;
  readonly executeDocker?: typeof exec;
}): Promise<"clean" | "uses" | "unknown"> {
  const cwd = dirname(opts.composeFile);
  try {
    const result = await (opts.executeDocker ?? exec)(
      [
        "docker",
        "compose",
        "--project-directory",
        cwd,
        "-f",
        opts.composeFile,
        "config",
        "--format",
        "json",
      ],
      {
        cwd,
        env: { ...opts.env },
        stdin: "ignore",
        timeoutMs: PROBE_TIMEOUT_MS,
        maxStdoutBytes: MODEL_BYTES,
        maxStderrBytes: 65_536,
      }
    );
    const output = `${result.stdout}\n${result.stderr}`;
    if (output.includes(OMITTED_ENCRYPTED_PLACEHOLDER)) {
      return "uses";
    }
    return result.exitCode === 0 && result.stdout.trim().startsWith("{")
      ? "clean"
      : "unknown";
  } catch {
    return "unknown";
  }
}

import { dirname } from "node:path";
import { OMITTED_ENCRYPTED_PLACEHOLDER } from "./project-env-config.ts";
import { exec } from "./shell.ts";

/** A rendered Compose model is a few KiB; this leaves room for large ones. */
const MODEL_BYTES = 4 * 1024 * 1024;
const PROBE_TIMEOUT_MS = 20_000;

/**
 * Stand-ins tried for every omitted value: empty, the placeholder, and a
 * second non-empty value. A model that does not use the values renders the
 * same with each; `${NAME:+x}` and `${NAME:-x}` tell empty from non-empty, and
 * a direct use tells the two placeholders apart.
 */
const STAND_INS = [
  "",
  OMITTED_ENCRYPTED_PLACEHOLDER,
  `${OMITTED_ENCRYPTED_PLACEHOLDER}-b`,
];

/**
 * Whether the project's own Compose model depends on values Hack left
 * undecrypted (HACK-2939). Compose renders the model (`docker compose
 * config`, every profile enabled) with its own rules: `extends` and
 * `include`, the `.env` file and `COMPOSE_*` settings, YAML and `$$` escapes,
 * conditional `${NAME:+x}` forms and the project name. The omitted values are
 * set to each stand-in in turn:
 *
 * - `clean`: every render succeeds and all are identical, so the model does
 *   not depend on the omitted values;
 * - `uses`: the renders differ, or one fails while another succeeds;
 * - `unknown`: Compose cannot render the model at all here.
 *
 * Only the user's Compose file is rendered: Hack's own generated override
 * receives the placeholder by design and holds plain string values.
 */
export async function composeModelUsesOmittedValues(opts: {
  readonly composeFile: string;
  readonly env: Readonly<Record<string, string>>;
  /** The names left undecrypted; their values in `env` are replaced. */
  readonly omitted: readonly string[];
  readonly executeDocker?: typeof exec;
}): Promise<"clean" | "uses" | "unknown"> {
  const cwd = dirname(opts.composeFile);
  const render = async (standIn: string): Promise<string | null> => {
    const env: Record<string, string> = { ...opts.env };
    for (const name of opts.omitted) {
      env[name] = standIn;
    }
    try {
      const result = await (opts.executeDocker ?? exec)(
        [
          "docker",
          "compose",
          "--project-directory",
          cwd,
          "--profile",
          "*",
          "-f",
          opts.composeFile,
          "config",
          "--format",
          "json",
        ],
        {
          cwd,
          env,
          stdin: "ignore",
          timeoutMs: PROBE_TIMEOUT_MS,
          maxStdoutBytes: MODEL_BYTES,
          maxStderrBytes: 65_536,
        }
      );
      return result.exitCode === 0 && result.stdout.trim().startsWith("{")
        ? result.stdout
        : null;
    } catch {
      return null;
    }
  };
  const models: (string | null)[] = [];
  for (const standIn of STAND_INS) {
    models.push(await render(standIn));
  }
  if (models.every((model) => model === null)) {
    return "unknown";
  }
  const [first, ...rest] = models;
  return first !== null && rest.every((model) => model === first)
    ? "clean"
    : "uses";
}

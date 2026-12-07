import { dirname, join } from "node:path";
import { YAML } from "bun";
import { readTextFile } from "./fs.ts";
import { isRecord } from "./guards.ts";
import { exec } from "./shell.ts";

const VARIABLES_BYTES = 1024 * 1024;
const PROBE_TIMEOUT_MS = 20_000;

/**
 * Whether the project's Compose inputs may depend on values Hack left
 * undecrypted (HACK-2939). Rendering the model with stand-in values cannot
 * prove independence (values varied together can cancel out), so this check
 * over-approximates: any sign of a use refuses, and a refusal only means the
 * key is needed, as before.
 *
 * - `uses` when an omitted name appears as a word anywhere in the project's
 *   Compose file or the `.env` beside it (the project `name:`, YAML escapes,
 *   conditional `${NAME:+x}` forms, dotenv chains), or when Compose's own
 *   variable list for the whole model (`docker compose config --variables`,
 *   every profile, `extends` files included) names one of them;
 * - `unknown` when the Compose file `include`s other projects (their own env
 *   is out of view) or Compose cannot list the model's variables;
 * - `clean` otherwise.
 */
export async function composeModelUsesOmittedValues(opts: {
  readonly composeFile: string;
  readonly env: Readonly<Record<string, string>>;
  /** The names left undecrypted. */
  readonly omitted: readonly string[];
  /**
   * Also `uses` when Compose's variable list for the model holds any name
   * with this prefix (a whole family of names Hack leaves out).
   */
  readonly omittedPrefix?: string;
  readonly executeDocker?: typeof exec;
}): Promise<"clean" | "uses" | "unknown"> {
  const cwd = dirname(opts.composeFile);
  const [compose, dotenv] = await Promise.all([
    readTextFile(opts.composeFile),
    readTextFile(join(cwd, ".env")),
  ]);
  const text = `${compose ?? ""}\n${dotenv ?? ""}`;
  if (opts.omitted.some((name) => mentions(text, name))) {
    return "uses";
  }
  if (composeIncludesOtherProjects(compose ?? "")) {
    return "unknown";
  }
  const variables = await modelVariables({ ...opts, cwd });
  if (variables === null) {
    return "unknown";
  }
  const prefix = opts.omittedPrefix;
  if (
    prefix !== undefined &&
    [...variables].some((name) => name.startsWith(prefix))
  ) {
    return "uses";
  }
  return opts.omitted.some((name) => variables.has(name)) ? "uses" : "clean";
}

/**
 * Whether the Compose document has a top-level `include`, read by parsing it
 * (quoted keys and JSON-form files included). A document that does not parse
 * counts as including, so the caller refuses.
 */
export function composeIncludesOtherProjects(text: string): boolean {
  if (text.trim() === "") {
    return false;
  }
  try {
    const parsed: unknown = YAML.parse(text);
    return !isRecord(parsed) || Object.hasOwn(parsed, "include");
  } catch {
    return true;
  }
}

/**
 * `name` as a whole word (letters, digits and `_` do not continue it), not
 * counting `$$NAME` or `$${NAME}`: Compose never substitutes an escaped `$$`.
 */
function mentions(text: string, name: string): boolean {
  const unescaped = text
    .replaceAll(`$$${name}`, "")
    .replaceAll(`$\${${name}`, "");
  return new RegExp(`(^|[^A-Za-z0-9_])${name}($|[^A-Za-z0-9_])`).test(
    unescaped
  );
}

async function modelVariables(opts: {
  readonly composeFile: string;
  readonly env: Readonly<Record<string, string>>;
  readonly cwd: string;
  readonly executeDocker?: typeof exec;
}): Promise<ReadonlySet<string> | null> {
  try {
    const result = await (opts.executeDocker ?? exec)(
      [
        "docker",
        "compose",
        "--project-directory",
        opts.cwd,
        "--profile",
        "*",
        "-f",
        opts.composeFile,
        "config",
        "--variables",
        "--format",
        "json",
      ],
      {
        cwd: opts.cwd,
        env: { ...opts.env },
        stdin: "ignore",
        timeoutMs: PROBE_TIMEOUT_MS,
        maxStdoutBytes: VARIABLES_BYTES,
        maxStderrBytes: 65_536,
      }
    );
    if (result.exitCode !== 0) {
      return null;
    }
    const parsed: unknown = JSON.parse(result.stdout);
    return isRecord(parsed) ? new Set(Object.keys(parsed)) : null;
  } catch {
    return null;
  }
}

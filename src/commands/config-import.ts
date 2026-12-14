import { resolve } from "node:path";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optJson, optPath } from "../cli/options.ts";
import type { ImportField } from "../lib/native-config-import-parser.ts";
import {
  UNROUTED_STORAGE_ADVICE,
  UNROUTED_STORAGE_CODE,
} from "../lib/native-config-import-plan.ts";
import { previewNativeConfigImport } from "../lib/native-config-import-preview.ts";

const spec = defineCommand({
  name: "import",
  summary:
    "Preview a bounded legacy config and Compose conversion without writes",
  group: "Project",
  description:
    "Requires --dry-run. Inspects the exact .hack/hack.config.json and docker-compose.yml pair, reports field mappings/refusals, and validates complete private candidates in memory. Does not export a draft, adopt resources, read keys or change project selection.",
  options: [
    defineOption({
      name: "dryRun",
      type: "boolean",
      long: "--dry-run",
      description: "Preview only; adoption and draft export are unavailable",
    } as const),
    optPath,
    optJson,
  ],
  positionals: [],
  subcommands: [],
} as const);

// Keep the v1 JSON report value-free. Human guidance is indexed by fixed
// refusal codes, never by an authored value or a compiler diagnostic.
function importAdvice(field: ImportField): string | undefined {
  switch (field.code) {
    case UNROUTED_STORAGE_CODE:
      return UNROUTED_STORAGE_ADVICE;
    case "isolated_ingress_unsupported":
      return "Keep the Compose file to preserve its isolated ingress network. A route alone cannot preserve isolation.";
    case "http_probe_contract_unsupported":
      return "Keep healthcheck.x-hack-http in the Compose file. Converting it would lose the HTTP startup timing.";
    case "native_application_pending":
      if (field.pointer === "/internal") {
        return "Keep internal DNS and TLS settings in hack.config.json. Native config does not apply them yet.";
      }
      if (field.pointer === "/logs") {
        return "Keep log backend and cleanup settings in hack.config.json. Native config does not apply them yet.";
      }
      return "Keep this setting in the existing project until native config applies it.";
    case "unsupported_network_policy":
      return "Keep the network declaration. Check whether the service uses an external network or custom driver options.";
    case "one_shot_label_contract_unsupported":
      return "Review the service labels, matching dev host, upstream, TLS and network attachments. Keep custom labels in Compose.";
    default:
      return;
  }
}

export const configImportCommand = withHandler(spec, async ({ ctx, args }) => {
  if (!args.options.dryRun) {
    throw new CliUsageError(
      "config import requires --dry-run; adoption and draft export are unavailable."
    );
  }
  const controller = new AbortController();
  const cancel = () => controller.abort();
  process.once("SIGINT", cancel);
  process.once("SIGTERM", cancel);
  try {
    const result = await previewNativeConfigImport({
      projectRoot: resolve(ctx.cwd, args.options.path ?? "."),
      signal: controller.signal,
    });
    if (args.options.json) {
      process.stdout.write(`${JSON.stringify(result.report, null, 2)}\n`);
    } else {
      const advice = new Set<string>();
      process.stdout.write(
        `Native import preview ${result.report.complete ? "complete" : "refused"}; no inputs or resources changed.\n`
      );
      for (const field of result.report.fields) {
        process.stdout.write(
          `${field.document} ${JSON.stringify(field.pointer || "/")} (${field.line}:${field.column}): ${field.status} ${field.code}\n`
        );
        const hint = importAdvice(field);
        if (hint) {
          advice.add(hint);
        }
      }
      for (const hint of advice) {
        process.stdout.write(`- ${hint}\n`);
      }
      if (result.report.complete || advice.size > 0) {
        process.stdout.write(
          "Import previews files only. Use hack config adopt --dry-run on the Compose backend to check existing resources.\n"
        );
      }
    }
    return result.report.complete ? 0 : 1;
  } finally {
    process.removeListener("SIGINT", cancel);
    process.removeListener("SIGTERM", cancel);
  }
});

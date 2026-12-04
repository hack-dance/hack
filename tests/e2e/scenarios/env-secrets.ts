import { randomBytes, randomUUID } from "node:crypto";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { parseDocument } from "yaml";
import { PROJECT_ENV_KEY_FILENAME } from "../../../src/constants.ts";
import { createMonorepoFixture } from "../fixture.ts";
import {
  type CliResult,
  expect,
  extractJsonObject,
  type Scenario,
  type ScenarioContext,
} from "../harness.ts";

type EnvListPayload = {
  readonly vars?: readonly {
    readonly key: string;
    readonly storage?: { readonly kind?: string };
  }[];
};

const SECRET_KEY = "E2E_SECRET";

/** Check exit status without logging argv or output that might contain a secret. */
function expectEnvSuccess(result: CliResult, message: string): void {
  expect({
    that: !result.timedOut && result.exitCode === 0,
    message: `${message} (got ${result.timedOut ? "timeout" : result.exitCode})`,
  });
}

async function checkSecretRoundTrip(opts: {
  readonly ctx: ScenarioContext;
  readonly version: "v1" | "v2";
}): Promise<void> {
  const { ctx, version } = opts;
  const fixture = await createMonorepoFixture({
    parentDir: ctx.tempRoot,
    withHackConfig: true,
  });
  if (version === "v1") {
    const legacyKey = randomBytes(32).toString("base64url");
    await writeFile(
      join(fixture.root, PROJECT_ENV_KEY_FILENAME),
      `${legacyKey}\n`,
      { mode: 0o600 }
    );
  }

  const secretValue = randomUUID();
  const add = await ctx.cli({
    args: [
      "env",
      "add",
      SECRET_KEY,
      secretValue,
      "--secret",
      "--allow-secret-argv",
    ],
    cwd: fixture.root,
  });
  expectEnvSuccess(add, `${version}: hack env add --secret should succeed`);

  const yamlPath = join(fixture.hackDir, "hack.env.default.yaml");
  const yamlText = await Bun.file(yamlPath).text();
  const layer = parseDocument(yamlText, { prettyErrors: false });
  expect({
    that: layer.errors.length === 0,
    message: `${version}: the env layer should be valid YAML`,
  });
  const secure = layer.getIn(["values", "global", SECRET_KEY, "secure"]);
  expect({
    that: typeof secure === "string" && secure.startsWith(`${version}:`),
    message: `${SECRET_KEY} should be stored with the ${version}: encrypted prefix in the env yaml`,
  });
  expect({
    that: !yamlText.includes(secretValue),
    message: `${version}: plaintext secret value must NOT appear in the env yaml`,
  });

  const masked = await ctx.cli({
    args: ["env", "list", "--json"],
    cwd: fixture.root,
  });
  expectEnvSuccess(masked, `${version}: env list --json should succeed`);
  const maskedPayload = extractJsonObject<EnvListPayload>({
    text: masked.stdout,
  });
  expect({
    that: maskedPayload !== null,
    message: `${version}: env list --json should emit parseable JSON on stdout`,
  });
  const maskedVar = maskedPayload?.vars?.find(
    (entry) => entry.key === SECRET_KEY
  );
  expect({
    that: maskedVar !== undefined,
    message: `${version}: env list --json should include ${SECRET_KEY}`,
  });
  expect({
    that: maskedVar?.storage?.kind === "secret",
    message: `${version}: env list --json should classify ${SECRET_KEY} storage.kind=secret`,
  });
  expect({
    that: maskedVar !== undefined && !("value" in maskedVar),
    message: `${version}: env list --json without --show-secrets must mask the value`,
  });

  const revealed = await ctx.cli({
    args: ["env", "get", SECRET_KEY],
    cwd: fixture.root,
  });
  expectEnvSuccess(revealed, `${version}: explicit env get should succeed`);
  expect({
    that: revealed.stdout === secretValue,
    message: `${version}: explicit env get should decrypt the secret`,
  });
  const plain = await ctx.cli({
    args: ["env", "get", "E2E_PLAIN"],
    cwd: fixture.root,
  });
  expect({
    that: plain.stdout === "plain-value",
    message: `${version}: pre-seeded plaintext value should resolve unchanged`,
  });
}

/** New projects use v2. Projects with a legacy key still round-trip v1. */
export const envSecretsScenario: Scenario = {
  name: "env-secrets",
  tier: "local",
  summary: "secret add is encrypted at rest and decrypts via env get",
  run: async (ctx) => {
    await checkSecretRoundTrip({ ctx, version: "v2" });
    await checkSecretRoundTrip({ ctx, version: "v1" });
  },
};

import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  classifyGlobalManagedAsset,
  type GlobalManagedAsset,
  writeGlobalManagedAssets,
} from "../src/lib/managed-global-assets.ts";
import {
  renderGlobalAlloyConfig,
  renderGlobalLokiConfigYaml,
  renderProjectBranchesSchemaJson,
  renderProjectConfigSchemaJson,
  renderProjectEnvSchemaJson,
  renderProjectManagedEnvSchemaJson,
} from "../src/templates.ts";

const OLDER_STATIC_COREFILE = [
  ".:53 {",
  "  template IN A {",
  "    match (^|.*\\.)hack\\.?$",
  '    answer "{{ .Name }} 60 IN A 172.30.0.2"',
  "    fallthrough",
  "  }",
  "  forward . 127.0.0.11",
  "  cache 30",
  "}",
  "",
].join("\n");

const NEWER_STATIC_COREFILE = [
  ".:53 {",
  "  template IN A {",
  "    match ((^|.*\\.)hack\\.?$|(^|.*\\.)hack\\.local\\.?$)",
  '    answer "{{ .Name }} 60 IN A 172.30.0.2"',
  "    fallthrough",
  "  }",
  "  template IN AAAA {",
  "    match ((^|.*\\.)hack\\.?$|(^|.*\\.)hack\\.local\\.?$)",
  "    rcode NOERROR",
  "    fallthrough",
  "  }",
  "  forward . 127.0.0.11",
  "  cache 30",
  "}",
  "",
].join("\n");

const CUSTOM_COREFILE = [
  ".:53 {",
  "  template IN A {",
  "    match (^|.*\\.)hack\\.?$",
  '    answer "{{ .Name }} 60 IN A 172.30.0.2"',
  "    fallthrough",
  "  }",
  "  forward . 1.1.1.1",
  "  cache 30",
  "}",
  "",
].join("\n");

const OLDER_ALLOY_V1 = [
  'discovery.docker "local" {',
  '  host = "unix:///var/run/docker.sock"',
  "}",
  "",
  'discovery.relabel "docker_compose" {',
  "  targets = discovery.docker.local.targets",
  "",
  "  // Only ingest Docker Compose containers (prevents unlabelled streams and avoids",
  "  // Loki rejecting huge backfills from random containers with very old timestamps).",
  "  rule {",
  '    action        = "keep"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_project"]',
  '    regex         = ".+"',
  "  }",
  "",
  "  // Promote useful Docker/Compose metadata into stable labels.",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_name"]',
  '    target_label  = "container"',
  "  }",
  "",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_service"]',
  '    target_label  = "service"',
  "  }",
  "",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_project"]',
  '    target_label  = "project"',
  "  }",
  "}",
  "",
  'loki.source.docker "default" {',
  '  host       = "unix:///var/run/docker.sock"',
  "  targets    = discovery.relabel.docker_compose.output",
  '  labels     = {"app" = "docker"}',
  "  forward_to = [loki.write.local.receiver]",
  "}",
  "",
  'loki.write "local" {',
  "  endpoint {",
  '    url = "http://loki:3100/loki/api/v1/push"',
  '    // Lower latency for local dev tailing (default is "1s")',
  '    batch_wait = "200ms"',
  "  }",
  "}",
  "",
].join("\n");

// Keep released schema bytes in .txt fixtures so formatters cannot rewrite them.
const OLDER_CONFIG_SCHEMA = await Bun.file(
  join(
    import.meta.dir,
    "fixtures/managed-schemas/v4.2.6/hack.config.schema.json.txt"
  )
).text();

test("classifyGlobalManagedAsset distinguishes missing, unchanged, older-hack, and hand-edited files", () => {
  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: null,
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("missing");

  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: NEWER_STATIC_COREFILE,
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("unchanged");

  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: NEWER_STATIC_COREFILE.replaceAll("\n", "\r\n"),
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("unchanged");

  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: OLDER_STATIC_COREFILE,
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("older-hack");

  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: CUSTOM_COREFILE,
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("hand-edited");

  // Changing the static proxy IP or match regex must classify as hand-edited.
  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: OLDER_STATIC_COREFILE.replace("172.30.0.2", "10.0.0.5"),
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("hand-edited");
  expect(
    classifyGlobalManagedAsset({
      kind: "corefile",
      existing: OLDER_STATIC_COREFILE.replace(
        "(^|.*\\.)hack\\.?$",
        "(^|.*\\.)evil\\.hack\\.?$"
      ),
      content: NEWER_STATIC_COREFILE,
    })
  ).toBe("hand-edited");

  const currentAlloy = renderGlobalAlloyConfig();
  expect(
    classifyGlobalManagedAsset({
      kind: "alloy",
      existing: OLDER_ALLOY_V1,
      content: currentAlloy,
    })
  ).toBe("older-hack");

  expect(
    classifyGlobalManagedAsset({
      kind: "alloy",
      existing: `${OLDER_ALLOY_V1}\n// custom user comment\n`,
      content: currentAlloy,
    })
  ).toBe("hand-edited");

  const currentLoki = renderGlobalLokiConfigYaml();
  const olderLoki = currentLoki.replace(
    "ingester:\n  lifecycler:\n    min_ready_duration: 0s\n\n",
    ""
  );
  expect(
    classifyGlobalManagedAsset({
      kind: "loki",
      existing: olderLoki,
      content: currentLoki,
    })
  ).toBe("older-hack");

  expect(
    classifyGlobalManagedAsset({
      kind: "loki",
      existing: `${olderLoki}\n# custom loki edit\n`,
      content: currentLoki,
    })
  ).toBe("hand-edited");

  expect(
    classifyGlobalManagedAsset({
      kind: "config-schema",
      existing: OLDER_CONFIG_SCHEMA,
      content: renderProjectConfigSchemaJson(),
    })
  ).toBe("older-hack");

  const customSchema = `${JSON.stringify(
    {
      $schema: "https://json-schema.org/draft/2020-12/schema",
      title: "hack.config.json",
      type: "object",
      additionalProperties: true,
      properties: {
        name: { type: "string" },
        my_custom_prop: { type: "string" },
      },
    },
    null,
    2
  )}\n`;
  expect(
    classifyGlobalManagedAsset({
      kind: "config-schema",
      existing: customSchema,
      content: renderProjectConfigSchemaJson(),
    })
  ).toBe("hand-edited");

  const editedPropertySchema = `${JSON.stringify(
    {
      $schema: "https://json-schema.org/draft/2020-12/schema",
      title: "hack.config.json",
      type: "object",
      additionalProperties: true,
      properties: {
        name: { type: "string", pattern: "^my-org-" },
        dev_host: { type: "integer" },
      },
    },
    null,
    2
  )}\n`;
  expect(
    classifyGlobalManagedAsset({
      kind: "config-schema",
      existing: editedPropertySchema,
      content: renderProjectConfigSchemaJson(),
    })
  ).toBe("hand-edited");

  // A familiar header with arbitrary constraints is not a released schema.
  for (const [kind, title, current] of [
    ["env-schema", "hack.env.json", renderProjectEnvSchemaJson()],
    [
      "managed-env-schema",
      "hack.env.managed.json",
      renderProjectManagedEnvSchemaJson(),
    ],
    [
      "branches-schema",
      "hack.branches.json",
      renderProjectBranchesSchemaJson(),
    ],
  ] as const) {
    const older = `${JSON.stringify(
      {
        $schema: "https://json-schema.org/draft/2020-12/schema",
        title,
        type: "object",
        additionalProperties: true,
        properties: {},
      },
      null,
      2
    )}\n`;
    expect(
      classifyGlobalManagedAsset({ kind, existing: older, content: current })
    ).toBe("hand-edited");
  }
});

test("current generated schemas are recognized when a later template differs", () => {
  for (const [kind, render] of [
    ["config-schema", renderProjectConfigSchemaJson],
    ["env-schema", renderProjectEnvSchemaJson],
    ["managed-env-schema", renderProjectManagedEnvSchemaJson],
    ["branches-schema", renderProjectBranchesSchemaJson],
  ] as const) {
    const existing = render();
    const content = existing.replace(
      "{",
      '{\n  "description": "Next release",'
    );
    expect(content).not.toBe(existing);
    expect(classifyGlobalManagedAsset({ kind, existing, content }), kind).toBe(
      "older-hack"
    );
  }
});

test("schema recognition preserves constraints and requires the matching release file", async () => {
  const env = renderProjectEnvSchemaJson();
  const edited = [
    env.replace(
      '"additionalProperties": true',
      '"additionalProperties": false'
    ),
    env.replace(
      '        "additionalProperties": true',
      '        "additionalProperties": false'
    ),
    env.replace('"plain_env",\n              "keychain"', '"plain_env"'),
    env.replace('"minLength": 1', '"minLength": 2'),
    env.replace('"key"\n        ]', '"key",\n          "source"\n        ]'),
  ];
  for (const existing of edited) {
    expect(existing).not.toBe(env);
    expect(
      classifyGlobalManagedAsset({ kind: "env-schema", existing, content: env })
    ).toBe("hand-edited");
  }
  const branches = await Bun.file(
    join(
      import.meta.dir,
      "fixtures/managed-schemas/v4.2.6/hack.branches.schema.json.txt"
    )
  ).text();
  const content = renderProjectBranchesSchemaJson();
  expect(
    classifyGlobalManagedAsset({
      kind: "branches-schema",
      existing: branches.replaceAll("\n", "\r\n"),
      content,
    })
  ).toBe("older-hack");
  expect(
    classifyGlobalManagedAsset({
      kind: "branches-schema",
      existing: branches.replace(
        '"additionalProperties": false',
        '"additionalProperties": true'
      ),
      content,
    })
  ).toBe("hand-edited");
  expect(
    classifyGlobalManagedAsset({
      kind: "config-schema",
      existing: branches,
      content: renderProjectConfigSchemaJson(),
    })
  ).toBe("hand-edited");
});

test("an edited env schema stays out of the default-yes batch and remains intact", async () => {
  const dir = await mkdtemp(join(tmpdir(), "hack-schema-prompts-"));
  try {
    const generated = join(dir, "hack.config.schema.json");
    const edited = join(dir, "hack.env.schema.json");
    const content = renderProjectEnvSchemaJson();
    const strict = content.replace(
      '"additionalProperties": true',
      '"additionalProperties": false'
    );
    expect(strict).not.toBe(content);
    await writeFile(generated, OLDER_CONFIG_SCHEMA);
    await writeFile(edited, strict);
    const prompts: {
      readonly message: string;
      readonly initialValue?: boolean;
    }[] = [];
    const result = await writeGlobalManagedAssets({
      assets: [
        { kind: "env-schema", path: edited, content },
        {
          kind: "config-schema",
          path: generated,
          content: renderProjectConfigSchemaJson(),
        },
      ],
      confirm: async (prompt) => {
        prompts.push(prompt);
        return prompt.initialValue === true;
      },
    });
    expect(prompts).toHaveLength(2);
    expect(prompts[0]?.initialValue).toBe(true);
    expect(prompts[0]?.message).toContain(generated);
    expect(prompts[0]?.message).not.toContain(edited);
    expect(prompts[1]?.initialValue).toBe(false);
    expect(prompts[1]?.message).toContain(edited);
    expect(result.kept).toEqual([edited]);
    expect(result.written).toEqual([generated]);
    expect(result.backups.map(({ path }) => path)).toEqual([generated]);
    expect(await readFile(edited, "utf8")).toBe(strict);
    expect(await readFile(generated, "utf8")).toBe(
      renderProjectConfigSchemaJson()
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("writeGlobalManagedAssets batches older-hack updates into one confirmation with .bak-<UTC> backups and prompts individually for hand-edited files", async () => {
  const dir = await mkdtemp(join(tmpdir(), "hack-managed-assets-"));
  try {
    const corefilePath = join(dir, "Corefile");
    const schemaPath = join(dir, "hack.config.schema.json");
    const customPath = join(dir, "custom.Corefile");
    const freshPath = join(dir, "fresh.schema.json");

    await writeFile(corefilePath, OLDER_STATIC_COREFILE);
    await writeFile(schemaPath, OLDER_CONFIG_SCHEMA);
    await writeFile(customPath, CUSTOM_COREFILE);

    const assets: readonly GlobalManagedAsset[] = [
      { kind: "corefile", path: corefilePath, content: NEWER_STATIC_COREFILE },
      {
        kind: "config-schema",
        path: schemaPath,
        content: renderProjectConfigSchemaJson(),
      },
      { kind: "corefile", path: customPath, content: NEWER_STATIC_COREFILE },
      {
        kind: "branches-schema",
        path: freshPath,
        content: renderProjectBranchesSchemaJson(),
      },
    ];

    const prompts: {
      readonly message: string;
      readonly initialValue?: boolean;
      readonly nonInteractive: string;
    }[] = [];

    const result = await writeGlobalManagedAssets({
      assets,
      now: new Date("2026-06-15T12:34:56Z"),
      confirm: async (opts) => {
        prompts.push({
          message: opts.message,
          initialValue: opts.initialValue,
          nonInteractive: opts.nonInteractive,
        });
        // Accept the single batched older-hack prompt, decline the hand-edited prompt.
        return prompts.length === 1;
      },
    });

    // Exactly 2 prompts total: 1 batched older-hack prompt + 1 individual hand-edited prompt.
    expect(prompts).toHaveLength(2);
    expect(prompts[0]?.initialValue).toBe(true);
    expect(prompts[0]?.nonInteractive).toBe("decline");
    expect(prompts[0]?.message).toContain("2 Hack-managed files");
    expect(prompts[0]?.message).toContain(corefilePath);
    expect(prompts[0]?.message).toContain(schemaPath);

    expect(prompts[1]?.initialValue).toBe(false);
    expect(prompts[1]?.message).toContain(customPath);
    expect(prompts[1]?.message).toContain("edited by hand");

    expect(result.written).toEqual([freshPath, corefilePath, schemaPath]);
    expect(result.kept).toEqual([customPath]);
    expect(result.backups).toHaveLength(2);

    // Verify new files and backups match exact bytes.
    expect(await readFile(corefilePath, "utf8")).toBe(NEWER_STATIC_COREFILE);
    expect(await readFile(schemaPath, "utf8")).toBe(
      renderProjectConfigSchemaJson()
    );
    expect(await readFile(customPath, "utf8")).toBe(CUSTOM_COREFILE);
    expect(await readFile(freshPath, "utf8")).toBe(
      renderProjectBranchesSchemaJson()
    );
    expect(
      await readFile(`${corefilePath}.bak-2026-06-15T123456Z`, "utf8")
    ).toBe(OLDER_STATIC_COREFILE);
    expect(await readFile(`${schemaPath}.bak-2026-06-15T123456Z`, "utf8")).toBe(
      OLDER_CONFIG_SCHEMA
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("writeGlobalManagedAssets declines older-hack replacements in non-interactive mode without overwriting", async () => {
  const dir = await mkdtemp(join(tmpdir(), "hack-managed-assets-ni-"));
  const previousNoInteractive = process.env.HACK_NO_INTERACTIVE;
  process.env.HACK_NO_INTERACTIVE = "1";
  try {
    const corefilePath = join(dir, "Corefile");
    await writeFile(corefilePath, OLDER_STATIC_COREFILE);

    const result = await writeGlobalManagedAssets({
      assets: [
        {
          kind: "corefile",
          path: corefilePath,
          content: NEWER_STATIC_COREFILE,
        },
      ],
    });

    expect(result.written).toEqual([]);
    expect(result.backups).toEqual([]);
    expect(result.kept).toEqual([corefilePath]);
    expect(await readFile(corefilePath, "utf8")).toBe(OLDER_STATIC_COREFILE);
  } finally {
    if (previousNoInteractive === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NO_INTERACTIVE");
    } else {
      process.env.HACK_NO_INTERACTIVE = previousNoInteractive;
    }
    await rm(dir, { recursive: true, force: true });
  }
});

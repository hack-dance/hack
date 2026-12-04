import type { PluginSkillName } from "./skill-references.ts";

interface SkillOpenAiMetadata {
  readonly displayName: string;
  readonly shortDescription: string;
  readonly defaultPrompt: string;
  readonly allowImplicitInvocation: boolean;
}

const SKILL_OPENAI_METADATA: Readonly<
  Record<PluginSkillName, SkillOpenAiMetadata>
> = {
  "hack-cli": {
    displayName: "Hack CLI",
    shortDescription: "Run services, logs, URLs, and workspaces",
    defaultPrompt:
      "Use $hack-cli to check this Hack project's status, start its services, and show its routed URLs.",
    allowImplicitInvocation: true,
  },
  "hack-branches": {
    displayName: "Hack Branches",
    shortDescription: "Run parallel branch instances and aliases",
    defaultPrompt:
      "Use $hack-branches to start an isolated branch instance for this branch and show its routed URLs.",
    allowImplicitInvocation: true,
  },
  "hack-env": {
    displayName: "Hack Env",
    shortDescription: "Manage overlays and local env overrides",
    defaultPrompt:
      "Use $hack-env to inspect this project's environment overlays and explain where a variable comes from without exposing secrets.",
    allowImplicitInvocation: true,
  },
  "hack-diagnose": {
    displayName: "Hack Diagnose",
    shortDescription: "Read-first diagnosis for Hack projects",
    defaultPrompt:
      "Use $hack-diagnose to inspect why this Hack project or service is unhealthy before changing anything.",
    allowImplicitInvocation: true,
  },
  "hack-config": {
    displayName: "Hack Config",
    shortDescription: "Validate and manage Hack project configs",
    defaultPrompt:
      "Use $hack-config to identify this project's config format, validate it, and inspect its settings without exposing secrets.",
    allowImplicitInvocation: true,
  },
  "hack-native": {
    displayName: "Hack Native",
    shortDescription: "Set up and recover Hack's native engine",
    defaultPrompt:
      "Use $hack-native to check native engine readiness and run read-only preflight before changing this project's engine.",
    allowImplicitInvocation: true,
  },
  "hack-feedback": {
    displayName: "Hack Feedback",
    shortDescription: "Draft privacy-reviewed Hack bug reports",
    defaultPrompt:
      "Use $hack-feedback to draft a privacy-reviewed offline issue report about this Hack problem.",
    allowImplicitInvocation: true,
  },
  "hack-init": {
    displayName: "Hack Init",
    shortDescription: "Onboard a repository to run with Hack",
    defaultPrompt:
      "Use $hack-init to configure this repository to run with Hack.",
    allowImplicitInvocation: true,
  },
  "hack-install": {
    displayName: "Hack Install",
    shortDescription: "Install, verify, upgrade, or roll back Hack",
    defaultPrompt:
      "Use $hack-install to verify the installed Hack CLI and check that this machine is ready.",
    allowImplicitInvocation: true,
  },
  "hack-remote": {
    displayName: "Hack Remote",
    shortDescription: "Prepare a Hack project on a remote host",
    defaultPrompt:
      "Use $hack-remote to prepare and verify this Hack project on a fresh remote machine or cloud environment.",
    allowImplicitInvocation: true,
  },
};

function yamlString(value: string): string {
  return JSON.stringify(value);
}

/** Render `agents/openai.yaml` for one packaged plugin skill. */
export function renderSkillOpenAiYaml(skill: PluginSkillName): string {
  const meta = SKILL_OPENAI_METADATA[skill];
  return [
    "interface:",
    `  display_name: ${yamlString(meta.displayName)}`,
    `  short_description: ${yamlString(meta.shortDescription)}`,
    `  default_prompt: ${yamlString(meta.defaultPrompt)}`,
    "",
    "policy:",
    `  allow_implicit_invocation: ${meta.allowImplicitInvocation ? "true" : "false"}`,
    "",
  ].join("\n");
}

/** Plugin-relative `skills/<skill>/agents/openai.yaml` map for every plugin skill. */
export function renderPluginSkillOpenAiYamls(
  skills: readonly PluginSkillName[]
): ReadonlyMap<string, string> {
  return new Map(
    skills.map(
      (skill) =>
        [
          `skills/${skill}/agents/openai.yaml`,
          renderSkillOpenAiYaml(skill),
        ] as const
    )
  );
}

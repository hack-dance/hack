/**
 * Project the same declarations as the CLI reference into a version-free
 * Rust build input. One JSON record per command keeps diffs local to the
 * edited command. No machine paths, handlers or environment are exported.
 */
import {
  RETIRED_AGENT_AUTOMATION_MESSAGE,
  RETIRED_AGENT_PRIMER_MESSAGE,
} from "../src/agents/explicit-integrations.ts";
import { initInventoryRules } from "../src/agents/init-assistant.ts";
import { renderAgentInitPatterns } from "../src/agents/init-patterns.ts";
import { knownIntegrationRenders } from "../src/agents/integration-ownership.ts";
import { HACK_AGENT_INTEGRATION_CONTENT_REVISION } from "../src/agents/integration-revision.ts";
import {
  renderOnboardingFrame,
  renderOnboardingTemplate,
} from "../src/agents/onboarding-prompt.ts";
import {
  type AnyCommandSpec,
  builtinOptions,
  type CliSpec,
  hasHandler,
  type OptionSpec,
} from "../src/cli/command.ts";
import { helpGroups } from "../src/cli/help.ts";
import { optEnv, optProject } from "../src/cli/options.ts";
import {
  GLOBAL_ALLOY_FILENAME,
  GLOBAL_BRANCHES_SCHEMA_FILENAME,
  GLOBAL_CONFIG_SCHEMA_FILENAME,
  GLOBAL_ENV_SCHEMA_FILENAME,
  GLOBAL_GRAFANA_DASHBOARD_FILENAME,
  GLOBAL_GRAFANA_DASHBOARDS_PROVISIONING_FILENAME,
  GLOBAL_GRAFANA_DATASOURCE_FILENAME,
  GLOBAL_LOKI_CONFIG_FILENAME,
  GLOBAL_MANAGED_ENV_SCHEMA_FILENAME,
} from "../src/constants.ts";
import { renderLaunchdPlist } from "../src/daemon/launchd.ts";
import { renderSystemdUnit } from "../src/daemon/systemd.ts";
import {
  ACTIVITY_ACTIONS,
  ACTIVITY_BACKENDS,
  ACTIVITY_ORIGINS,
  ACTIVITY_OUTCOMES,
  AGENT_ORIGIN_ENV_KEYS,
} from "../src/lib/activity-log.ts";
import { HACK_ERROR_CODES } from "../src/lib/cli-result.ts";
import { STOP_CONTAINER_LIST_FORMAT } from "../src/lib/compose-instance-stop.ts";
import { DATA_BACKUP_BACKING_PROOF_SCRIPT } from "../src/lib/data-backup-backing-proof.ts";
import {
  DATA_BACKUP_ARCHIVE_DIGEST_SCRIPT,
  DATA_BACKUP_DIGEST_SCRIPT,
  dataBackupHelperImage,
} from "../src/lib/data-backup-format.ts";
import { MOUNT_EVENTS_ARGV } from "../src/lib/data-backup-mount-monitor.ts";
import {
  DOCKER_DAEMON_ID_TIMEOUT_MS,
  DOCKER_HELPER_NAMES,
  ENGINE_SELECTION_NAMES,
} from "../src/lib/docker-helper-environment.ts";
import {
  DOCTOR_CHECK_IDS,
  doctorMetadata,
} from "../src/lib/doctor-metadata.ts";
import {
  renderLinuxDnsUdevRule,
  renderLinuxDnsUnit,
} from "../src/lib/linux-dns.ts";
import { ADOPTION_PROTOCOL } from "../src/lib/native-compose-adoption-formats.ts";
import { NATIVE_COMPOSE_BUILD_IMAGE_FORMAT } from "../src/lib/native-compose-build.ts";
import {
  NATIVE_COMPOSE_INGRESS_FORMATS,
  NATIVE_COMPOSE_ONEOFF_LABEL_FORMAT,
  NATIVE_COMPOSE_OWNERSHIP_FORMATS,
  NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
  NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
} from "../src/lib/native-compose-engine-reads.ts";
import { STDIN_INSTALL_SCRIPT } from "../src/lib/privileged-install.ts";
import { INGRESS_INSPECT_ARGS } from "../src/lib/proxy-ingress-addresses.ts";
import { RUNTIME_INSPECT_FORMAT } from "../src/lib/runtime-projects.ts";
import { SERVICE_FILE_PROTOCOL } from "../src/lib/service-files.ts";
import { TARGET_REFUSALS } from "../src/lib/target-inspect.ts";
import {
  TASK_CATALOG_REFUSALS,
  TASK_RECIPE_REFUSALS,
} from "../src/lib/task-catalog.ts";
import {
  COMPOSE_SERVICE_GRANTS,
  TASK_EFFECTS,
  taskProgramRules,
  UNGRANTED_CAPABILITIES,
} from "../src/lib/task-catalog-recipe.ts";
import { vettedRootCommand } from "../src/lib/vetted-env.ts";
import { type McpTarget, renderMcpConfigSnippet } from "../src/mcp/install.ts";
import {
  renderGlobalAlloyConfig,
  renderGlobalCaddyCompose,
  renderGlobalCoreDnsConfig,
  renderGlobalGrafanaDashboardsProvisioningYaml,
  renderGlobalGrafanaDatasourceYaml,
  renderGlobalGrafanaLogsDashboardJson,
  renderGlobalLoggingCompose,
  renderGlobalLokiConfigYaml,
  renderProjectBranchesSchemaJson,
  renderProjectConfigSchemaJson,
  renderProjectEnvSchemaJson,
  renderProjectManagedEnvSchemaJson,
} from "../src/templates.ts";

const COMMAND = /^[A-Za-z0-9][A-Za-z0-9:_-]*$/;

/** Project only static text. Configuration paths are resolved at invocation,
 * and an explicit MCP bundle must still pass full verification. */
export function agentText(): string {
  function snippet(target: McpTarget): string {
    const result = renderMcpConfigSnippet({
      target,
      scope: "project",
      projectRoot: "/",
    });
    if (!result.ok) {
      throw new Error("Cannot render standard MCP configuration");
    }
    return result.content;
  }
  const content = {
    inventory: initInventoryRules(),
    onboarding: {
      fresh: renderOnboardingTemplate({
        mode: "new-project",
        inventory: "{{inventory}}",
      }),
      existing: renderOnboardingTemplate({
        mode: "existing-project",
        projectName: "{{project}}",
        devHost: "{{host}}",
        inventory: "{{inventory}}",
      }),
      created: renderOnboardingFrame({
        entryPoint: { kind: "init-with", scaffold: "created" },
      }).before,
      skipped: renderOnboardingFrame({
        entryPoint: { kind: "init-with", scaffold: "existing" },
      }).before,
      init: renderOnboardingFrame({ entryPoint: { kind: "agent-init" } }).after,
    },
    skills: {
      cli: knownIntegrationRenders("hack-cli-skill"),
      init: knownIntegrationRenders("hack-init-skill"),
      cursor: knownIntegrationRenders("cursor-rules"),
    },
    revision: HACK_AGENT_INTEGRATION_CONTENT_REVISION,
    retired: RETIRED_AGENT_AUTOMATION_MESSAGE,
    prime: RETIRED_AGENT_PRIMER_MESSAGE,
    patterns: renderAgentInitPatterns(),
    cursor: snippet("cursor"),
    claude: snippet("claude"),
    codex: snippet("codex"),
  };
  return `${JSON.stringify(content, null, 2)}\n`;
}

/** Export presentation metadata only. Doctor owns the observations and repair checks. */
export function doctorCatalog(): string {
  const data = Object.fromEntries(
    DOCTOR_CHECK_IDS.map((id) => [id, doctorMetadata({ id })])
  );
  return `${JSON.stringify(data, null, 2)}\n`;
}

/** Keep the activity reader's public vocabulary closed in both CLIs. */
export function activityCatalog(): string {
  const fields = {
    actions: ACTIVITY_ACTIONS,
    backends: ACTIVITY_BACKENDS,
    origins: ACTIVITY_ORIGINS,
    outcomes: ACTIVITY_OUTCOMES,
    agentMarkers: AGENT_ORIGIN_ENV_KEYS,
    errors: HACK_ERROR_CODES,
  };
  return `${JSON.stringify(fields, null, 2)}\n`;
}

/** Ship the actual Compose documents, container configs and browser schemas. */
export function globalAssets(): string {
  const proxy = (fixed: boolean) => ({
    compose: [false, true].map((startInterval) =>
      renderGlobalCaddyCompose({
        useStaticCoreDnsIp: fixed,
        useStaticCaddyIp: fixed,
        startInterval,
        bindAddress: "BIND",
      })
    ),
    corefile: renderGlobalCoreDnsConfig({ useStaticCaddyIp: fixed }),
  });
  const catalog = {
    rootCommand: vettedRootCommand([]),
    stdinInstall: STDIN_INSTALL_SCRIPT,
    fixed: proxy(true),
    dynamic: proxy(false),
    schemas: {
      [GLOBAL_CONFIG_SCHEMA_FILENAME]: renderProjectConfigSchemaJson(),
      [GLOBAL_ENV_SCHEMA_FILENAME]: renderProjectEnvSchemaJson(),
      [GLOBAL_MANAGED_ENV_SCHEMA_FILENAME]: renderProjectManagedEnvSchemaJson(),
      [GLOBAL_BRANCHES_SCHEMA_FILENAME]: renderProjectBranchesSchemaJson(),
    },
    logging: {
      compose: [false, true].map((startInterval) =>
        renderGlobalLoggingCompose({ startInterval })
      ),
      files: {
        [GLOBAL_ALLOY_FILENAME]: renderGlobalAlloyConfig(),
        [GLOBAL_LOKI_CONFIG_FILENAME]: renderGlobalLokiConfigYaml(),
        [GLOBAL_GRAFANA_DATASOURCE_FILENAME]:
          renderGlobalGrafanaDatasourceYaml(),
        [GLOBAL_GRAFANA_DASHBOARDS_PROVISIONING_FILENAME]:
          renderGlobalGrafanaDashboardsProvisioningYaml(),
        [GLOBAL_GRAFANA_DASHBOARD_FILENAME]:
          renderGlobalGrafanaLogsDashboardJson(),
      },
    },
  };
  return `${JSON.stringify(catalog, null, 2)}\n`;
}

/** Keep the login job's argument vector and service environment aligned. */
export function daemonPlistTemplate(): string {
  return renderLaunchdPlist({
    hackBinPath: "/template/bin/hack",
    home: "/template/user",
    runAtLoad: true,
    guiSessionOnly: true,
  });
}

/** Use a synthetic path so status can check the installed unit for drift. */
export function daemonUnitTemplate(): string {
  const unit = renderSystemdUnit({ hackBinPath: "/template/bin/hack" });
  if (!unit) {
    throw new Error("Cannot render the reference hackd unit");
  }
  return unit;
}

/** Keep Docker transport, ownership listings and file reads aligned. */
export function dockerCatalog(): string {
  const fields = {
    transport: [...DOCKER_HELPER_NAMES],
    selection: ENGINE_SELECTION_NAMES,
    daemonTimeoutMs: DOCKER_DAEMON_ID_TIMEOUT_MS,
    containerList: STOP_CONTAINER_LIST_FORMAT,
    adoption: ADOPTION_PROTOCOL,
    authored: NATIVE_COMPOSE_OWNERSHIP_FORMATS,
    authoredImage: NATIVE_COMPOSE_BUILD_IMAGE_FORMAT,
    authoredRoutes: {
      network: NATIVE_COMPOSE_INGRESS_FORMATS.network,
      proxy: NATIVE_COMPOSE_INGRESS_FORMATS.proxy,
      inventory: NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
      target: NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
      oneoff: NATIVE_COMPOSE_ONEOFF_LABEL_FORMAT,
    },
    backup: {
      image: dataBackupHelperImage(),
      tree: DATA_BACKUP_DIGEST_SCRIPT,
      archive: DATA_BACKUP_ARCHIVE_DIGEST_SCRIPT,
      backing: DATA_BACKUP_BACKING_PROOF_SCRIPT,
      events: MOUNT_EVENTS_ARGV.slice(1),
    },
    ingressInspect: INGRESS_INSPECT_ARGS,
    runtimeInspect: RUNTIME_INSPECT_FORMAT,
    files: SERVICE_FILE_PROTOCOL,
    linuxDnsUnit: renderLinuxDnsUnit({ domains: ["route.invalid"] }),
    linuxDnsRule: renderLinuxDnsUdevRule(),
  };
  return `${JSON.stringify(fields, null, 2)}\n`;
}

/** Keep project inspection diagnostics and the closed task vocabulary in sync. */
export function inspectionCatalog(): string {
  const fields = {
    target: TARGET_REFUSALS,
    catalog: TASK_CATALOG_REFUSALS,
    recipe: TASK_RECIPE_REFUSALS,
    grants: COMPOSE_SERVICE_GRANTS,
    ungranted: UNGRANTED_CAPABILITIES,
    effects: TASK_EFFECTS,
    programs: taskProgramRules(),
  };
  return `${JSON.stringify(fields, null, 2)}\n`;
}

function option(opt: OptionSpec) {
  return {
    long: opt.long.slice(2),
    short: opt.short?.slice(1),
    flag: opt.type === "boolean",
    hint: opt.valueHint,
    description: opt.description,
    default: opt.defaultValue || undefined,
  };
}

export function cliCatalog(cli: CliSpec): string {
  const rows = [
    JSON.stringify({
      summary: cli.summary,
      highlights: cli.highlights ?? [],
      groups: helpGroups(),
      globals: cli.globalOptions.map(option),
      builtins: builtinOptions().map(option),
    }),
  ];
  function visit(cmd: AnyCommandSpec, parent: string) {
    if (!COMMAND.test(cmd.name)) {
      throw new Error("Unsupported command name");
    }
    rows.push(
      JSON.stringify({
        parent,
        name: cmd.name,
        group: cmd.group,
        summary: cmd.summary,
        description: cmd.description,
        expand: cmd.expandInRootHelp || undefined,
        handler: hasHandler(cmd),
        shared_env: cmd.options.includes(optEnv) || undefined,
        shared_project: cmd.options.includes(optProject) || undefined,
        sensitive_error: cmd.sensitiveOutputError,
        options: cmd.options.map(option),
        positionals: cmd.positionals.map((pos) => ({
          name: pos.name,
          multiple: pos.multiple || undefined,
          passthrough: pos.passthrough || undefined,
          required: pos.required || undefined,
        })),
      })
    );
    const path = parent ? `${parent} ${cmd.name}` : cmd.name;
    for (const child of cmd.subcommands) {
      visit(child, path);
    }
  }
  for (const command of cli.commands) {
    visit(command, "");
  }
  return `${rows.join("\n")}\n`;
}

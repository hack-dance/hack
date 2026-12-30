import { lstat, readdir, realpath } from "node:fs/promises";
import { dirname, join } from "node:path";
import { YAML } from "bun";
import {
  buildBranchComposeOverride,
  buildInternalExtraHosts,
  readComposeServicesForInternalOverride,
  renderInternalOverride,
  resolveBranchAliasHost,
  resolveCaddyHostsForBranch,
  resolveInternalSettings,
  resolveRuntimeDevHost,
} from "../commands/project.ts";
import { internalOverrideStorePath } from "../lib/compose-internal-override-store.ts";
import {
  composeEnvGlobalReferenceName,
  composeEnvReferenceName,
  EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE,
  GENERATED_COMPOSE_ENV_OVERRIDE_HEADER,
} from "../lib/compose-managed-env.ts";
import { resolveDesktopComposeProjectName } from "../lib/compose-project-name.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { isRecord } from "../lib/guards.ts";
import { resolveHostCaBundleSource } from "../lib/host-ca-bundle.ts";
import { resolveInternalExtraHosts } from "../lib/internal-extra-hosts.ts";
import {
  findHackHostTrustBundlePath,
  findHackLocalCaCertPath,
} from "../lib/local-ca.ts";
import { readReplaceablePrivateFile } from "../lib/private-file.ts";
import type { ProjectContext, readProjectConfig } from "../lib/project.ts";
import {
  defaultIngressAddressDeps,
  resolveIngressAddresses,
} from "../lib/proxy-ingress-addresses.ts";
import { buildRuntimeHostMetadataOverride } from "../lib/runtime-host-metadata.ts";

type Instance = {
  readonly project: ProjectContext;
  readonly cfg: Awaited<ReturnType<typeof readProjectConfig>>;
  readonly branch: string | null;
  readonly composeProject: string;
  readonly env: Readonly<Record<string, string>>;
};

const OVERRIDE = /^(?:docker-)?compose(?:\..+)?\.override\.ya?ml$/i;
const KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
const UNSUPPORTED_YAML = /[&*!%]/;
const EMPTY_MAPPING_SPACE = /: \n/g;

async function optional(path: string) {
  try {
    return await lstat(path);
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw error;
  }
}

function uncertain() {
  return new Error("Cannot verify stopped Compose inputs.");
}

async function privateInput(path: string) {
  const before = await optional(path);
  if (!before) {
    return null;
  }
  const dir = dirname(path);
  const parent = await lstat(dir);
  if (
    !parent.isDirectory() ||
    (await realpath(dir)) !== dir ||
    parent.uid !== process.getuid?.() ||
    parent.mode & 0o022 ||
    !before.isFile() ||
    before.uid !== parent.uid ||
    before.nlink !== 1 ||
    (before.mode & 0o777) !== 0o600
  ) {
    throw uncertain();
  }
  const file = await readReplaceablePrivateFile({
    path,
    directories: [dir],
    maxBytes: 1024 * 1024,
    refusal: uncertain,
  });
  const after = await lstat(path);
  if (
    !file ||
    before.ino !== after.ino ||
    before.dev !== after.dev ||
    before.ctimeMs !== after.ctimeMs ||
    Buffer.byteLength(file.text) !== before.size
  ) {
    throw uncertain();
  }
  return file.text;
}

// The canonical writer emits only service-scoped interpolation references.
// A matching comment or a recognizable filename alone proves nothing.
function references(text: string, services: Record<string, unknown>): boolean {
  if (text === EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE) {
    return true;
  }
  const body = text.startsWith(GENERATED_COMPOSE_ENV_OVERRIDE_HEADER)
    ? text.slice(GENERATED_COMPOSE_ENV_OVERRIDE_HEADER.length)
    : text;
  if (!body.startsWith("services:\n") || UNSUPPORTED_YAML.test(body)) {
    return false;
  }
  const doc: unknown = YAML.parse(body);
  if (
    !(isRecord(doc) && isRecord(doc.services)) ||
    Object.keys(doc).length !== 1 ||
    Object.keys(doc.services).length === 0
  ) {
    return false;
  }
  for (const [service, spec] of Object.entries(doc.services)) {
    if (
      !(Object.hasOwn(services, service) && isRecord(spec)) ||
      Object.keys(spec).length !== 1 ||
      !isRecord(spec.environment) ||
      Object.keys(spec.environment).length === 0
    ) {
      return false;
    }
    for (const [key, value] of Object.entries(spec.environment)) {
      if (
        !(
          KEY.test(key) &&
          [
            composeEnvReferenceName({ service, key }),
            composeEnvGlobalReferenceName({ key }),
          ].some((name) => value === `\${${name}}`)
        )
      ) {
        return false;
      }
    }
  }
  const rendered = YAML.stringify(doc, null, 2).replaceAll(
    EMPTY_MAPPING_SPACE,
    ":\n"
  );
  return body === (rendered.endsWith("\n") ? rendered : `${rendered}\n`);
}

// Only reuse recorded ingress addresses and existing public mounts. Selection
// must never refresh DNS, change trust permissions or copy a host CA bundle.
async function recordedInternal(
  opts: Instance & { devHost: string; aliasHost: string | null }
) {
  const { project, cfg } = opts;
  const internal = resolveInternalSettings(cfg);
  if ((await resolveHostCaBundleSource()).source !== null) {
    throw uncertain();
  }
  const { hosts: managedExtraHosts } = await resolveInternalExtraHosts({
    ...project,
    staticHosts: internal.extraHosts ?? undefined,
  });
  const addresses = internal.dns
    ? await resolveIngressAddresses(
        {
          ...defaultIngressAddressDeps(resolveGlobalHackDir()),
          exec: () => {
            throw uncertain();
          },
          writeRecord: () => {
            throw uncertain();
          },
          forgetRecord: () => {
            throw uncertain();
          },
        },
        "recorded"
      )
    : null;
  const caddyHosts = addresses?.caddy
    ? await resolveCaddyHostsForBranch({
        ...opts,
        composeFile: project.composeFile,
      })
    : [];
  const caPath = internal.tls ? await findHackLocalCaCertPath() : null;
  return renderInternalOverride({
    services: await readComposeServicesForInternalOverride(project.composeFile),
    extraHosts: buildInternalExtraHosts({
      caddyHosts,
      caddyIp: addresses?.caddy ?? null,
      managedExtraHosts,
    }),
    dnsServer: addresses?.coreDns ?? null,
    caPath,
    trustBundlePath: caPath ? await findHackHostTrustBundlePath() : null,
  });
}

async function verifyGenerated(
  opts: Instance,
  runtime: string,
  labels: string | null,
  internal: string | null
) {
  const { project, branch, cfg, composeProject } = opts;
  const devHost = await resolveRuntimeDevHost({ project, branch });
  const aliasHost = resolveBranchAliasHost({ devHost, cfg });
  const expected = branch
    ? await buildBranchComposeOverride({ project, branch, devHost, aliasHost })
    : null;
  if (
    labels !== expected ||
    (internal !== null &&
      internal !== (await recordedInternal({ ...opts, devHost, aliasHost })))
  ) {
    return false;
  }
  const base = await Bun.file(project.composeFile).text();
  return (
    runtime.includes("\n      HACK_RUNTIME_METADATA: ") &&
    runtime ===
      buildRuntimeHostMetadataOverride({
        composeYamls: labels ? [base, labels] : [base],
        branch,
        devHost,
        aliasHost,
        composeProject,
      })
  );
}

// Shared references can come from the main copy. Never let a branch
// validate them with its own name or run a dynamic name probe here.
async function matchesMain(opts: Instance, runtime: string) {
  const name = await resolveDesktopComposeProjectName({
    project: opts.project,
    cfg: opts.cfg,
    env: opts.env,
    executeDocker: () => {
      throw uncertain();
    },
  });
  if (!name) {
    return false;
  }
  return verifyGenerated(
    { ...opts, branch: null, composeProject: name },
    runtime,
    null,
    null
  );
}

async function knownInputs(
  cwd: string,
  branch: string | null,
  mainFile: string,
  envFile: string
) {
  const common = join(cwd, ".internal");
  for (const path of [cwd, common]) {
    const info = await optional(path);
    if (!info) {
      continue;
    }
    if (
      !info.isDirectory() ||
      (await readdir(path)).some(
        (name) =>
          OVERRIDE.test(name) && ![mainFile, envFile].includes(join(path, name))
      )
    ) {
      return false;
    }
  }
  if (branch) {
    const dir = await optional(join(cwd, ".branch"));
    if (dir && !dir.isDirectory()) {
      return false;
    }
  }
  return true;
}

/** A successful down removes its saved launch, but keeps generated inputs.
 * Verify the selected copy and any shared main metadata under their own names.
 * Every other extra input may introduce volumes missing from the base model. */
export async function stoppedInputs(
  opts: Instance,
  services: Record<string, unknown>
): Promise<"generated" | "empty" | "unknown"> {
  const { project, branch, env } = opts;
  const cwd = project.projectDir;
  if (
    env.COMPOSE_FILE ||
    process.env.COMPOSE_FILE ||
    env.COMPOSE_ENV_FILES ||
    process.env.COMPOSE_ENV_FILES
  ) {
    return "unknown";
  }
  const common = join(cwd, ".internal");
  const mainFile = join(common, "compose.runtime.override.yml");
  const runtimeFile = branch
    ? join(cwd, ".branch", `compose.${branch}.runtime.override.yml`)
    : mainFile;
  const envFile = join(common, "compose.env.override.yml");
  if (!(await knownInputs(cwd, branch, mainFile, envFile))) {
    return "unknown";
  }
  const sibling = branch ? await privateInput(mainFile) : null;
  if (sibling !== null && !(await matchesMain(opts, sibling))) {
    return "unknown";
  }
  const runtime = await privateInput(runtimeFile);
  const envText = await privateInput(envFile);
  const labels = branch
    ? await privateInput(join(cwd, ".branch", `compose.${branch}.override.yml`))
    : null;
  const internal = await privateInput(
    internalOverrideStorePath({
      hackHome: resolveGlobalHackDir(),
      projectDir: cwd,
      branch,
    })
  );
  if (envText !== null && !references(envText, services)) {
    return "unknown";
  }
  if (runtime === null) {
    if (labels !== null || internal !== null) {
      return "unknown";
    }
    if (sibling !== null) {
      return "generated";
    }
    return envText === null ? "empty" : "unknown";
  }
  return (await verifyGenerated(opts, runtime, labels, internal))
    ? "generated"
    : "unknown";
}

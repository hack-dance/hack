import { resolve } from "node:path";
import { DEFAULT_INGRESS_NETWORK } from "../constants.ts";
import {
  composeEnvOverridePath,
  isEquivalentRetainedComposeEnvOverride,
} from "./compose-env-at-rest.ts";
import { isRecord } from "./guards.ts";
import { resolveHackInternalTrustMounts } from "./local-ca.ts";
import {
  acquireLegacyComposeBranch,
  type LegacyComposeBranchProof,
} from "./native-compose-adoption-branch.ts";
import {
  acquireLegacyComposeBuildSource,
  type LegacyComposeBuildSourceProof,
} from "./native-compose-adoption-build.ts";
import {
  inspectLegacyComposeRetainedBuildImages,
  type LegacyComposeRetainedBuildImage,
} from "./native-compose-adoption-build-images.ts";
import {
  legacyComposeAdoptionCandidateSupported,
  legacyComposeAdoptionLayoutSupported,
} from "./native-compose-adoption-contract.ts";
import {
  type LegacyComposeRetainedFileProof,
  legacyComposeRetainedFileGrants,
  observeLegacyComposeRetainedFileProof,
  observeLegacyComposeRetainedFileSources,
} from "./native-compose-adoption-files.ts";
import { retainLegacyAdoptionLocalRefusal } from "./native-compose-adoption-local.ts";
import {
  type LegacyComposeStorageIntent,
  planLegacyComposeAdoption,
  planLegacyComposeRetainedBasicBuildAdoption,
  planLegacyComposeRetainedFileAdoption,
  planLegacyComposeRetainedRoutingAdoption,
  planLegacyComposeSourceBindAdoption,
} from "./native-compose-adoption-plan.ts";
import {
  hasLegacyComposeGeneratedSources,
  LegacyComposeAdoptionProjection,
  legacyAdoptionInternalOverridePath,
} from "./native-compose-adoption-projection.ts";
import { legacyComposeRetainedPlan } from "./native-compose-adoption-readiness.ts";
import {
  inspectLegacyComposeRetainedRouting,
  type LegacyComposeRetainedRoutingProof,
} from "./native-compose-adoption-routing.ts";
import { inspectLegacyComposeContainerStates } from "./native-compose-adoption-runtime.ts";
import {
  acquireLegacyComposeSourceBind,
  type LegacyComposeSourceBindProof,
} from "./native-compose-adoption-source-bind.ts";
import { inspectNativeComposeContainers } from "./native-compose-batch-inspect.ts";
import {
  type NativeComposeIngressBinding,
  observeNativeComposeIngress,
} from "./native-compose-ingress.ts";
import {
  createNativeComposeProbe,
  NativeComposeOwnershipError,
  nativeComposeProbeFailure,
} from "./native-compose-ownership.ts";
import { isDirectoryModeRefusal } from "./native-compose-private-state.ts";
import {
  acquireLegacyAdoptionSourceInputs,
  type NativeConfigImportSourceIdentity,
} from "./native-config-import-inputs.ts";
import {
  freezeImportValue,
  mapLegacyNativeBranchStorageAdoption,
  mapLegacyNativeRetainedBasicBuild,
  mapLegacyNativeRetainedFileStorage,
  mapLegacyNativeRetainedRouting,
  mapLegacyNativeRetainedSourceBind,
  mapLegacyNativeStorageAdoption,
  UNROUTED_STORAGE_CODE,
} from "./native-config-import-plan.ts";
import type { LegacyComposeSourceBindIntent } from "./native-config-import-storage.ts";

const ID = /^[a-f0-9]{64}$/;
/**
 * Docker lists an endpoint that is not joined to a sandbox as `ep-<endpoint>`
 * in a bridge's `.Containers`. That happens for a moment on every container
 * start (endpoint created, sandbox not yet joined) and exit (sandbox left,
 * endpoint not yet deleted), and the bridge read takes no container lock.
 */
const ENDPOINT_PLACEHOLDER = /^ep-[a-f0-9]{64}$/;
const NAME = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,254}$/;
const ENGINE_ID = /^[a-zA-Z0-9:._-]{1,128}$/;
const TIME = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)$/;
const PROJECT = "com.docker.compose.project";
const VERSION = "io.hack.native-config.version";
const ROUTING = [
  "PATH",
  "DOCKER_HOST",
  "DOCKER_CONTEXT",
  "DOCKER_CONFIG",
  "DOCKER_TLS_VERIFY",
  "DOCKER_CERT_PATH",
  "DOCKER_API_VERSION",
  "CI",
  "HACK_EXECUTION_MODE",
] as const;
const formats = {
  container: {
    list: `{"id":{{json .ID}},"name":{{json .Names}},"project":{{json (.Label "${PROJECT}")}}}`,
    inspect: `{"id":{{json .Id}},"name":{{json .Name}},"project":{{json (index .Config.Labels "${PROJECT}")}},"native":{{json (index .Config.Labels "${VERSION}")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"number":{{json (index .Config.Labels "com.docker.compose.container-number")}},"oneoff":{{json (index .Config.Labels "com.docker.compose.oneoff")}},"running":{{json .State.Running}},"workingDir":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}},"configFiles":{{json (index .Config.Labels "com.docker.compose.project.config_files")}},"mounts":[{{range $i, $m := .Mounts}}{{if $i}},{{end}}{"type":{{json $m.Type}},"name":{{$name := ""}}{{range $key, $value := $m}}{{if eq $key "Name"}}{{$name = $value}}{{end}}{{end}}{{json $name}},"source":{{json $m.Source}},"target":{{json $m.Destination}},"rw":{{json $m.RW}}}{{end}}],"networks":[{{$first := true}}{{range $name, $n := .NetworkSettings.Networks}}{{if not $first}},{{end}}{{$first = false}}{"name":{{json $name}},"id":{{json $n.NetworkID}}}{{end}}]}`,
  },
  volume: {
    list: `{"id":{{json .Name}},"name":{{json .Name}},"project":{{json (.Label "${PROJECT}")}}}`,
    inspect: `{"id":{{json .Name}},"name":{{json .Name}},"project":{{json (index .Labels "${PROJECT}")}},"native":{{json (index .Labels "${VERSION}")}},"storage":{{json (index .Labels "com.docker.compose.volume")}},"createdAt":{{json .CreatedAt}},"driver":{{json .Driver}},"scope":{{json .Scope}},"mountpoint":{{json .Mountpoint}},"options":{{json .Options}}}`,
  },
  network: {
    list: `{"id":{{json .ID}},"name":{{json .Name}},"project":{{json (.Label "${PROJECT}")}}}`,
    inspect: `{"id":{{json .Id}},"name":{{json .Name}},"project":{{json (index .Labels "${PROJECT}")}},"native":{{json (index .Labels "${VERSION}")}},"logical":{{json (index .Labels "com.docker.compose.network")}},"createdAt":{{json .Created}},"driver":{{json .Driver}},"scope":{{json .Scope}},"internal":{{json .Internal}},"containers":[{{$first := true}}{{range $id, $c := .Containers}}{{if not $first}},{{end}}{{$first = false}}{{json $id}}{{end}}]}`,
  },
} as const;
/** Observation text only: only omitted bind Name defaults empty; present values stay literal. */
export const legacyComposeAdoptionContainerInspectFormat =
  formats.container.inspect;
const CUSTOM_CONTAINER_NETWORK_FORMAT = formats.container.inspect.replace(
  '"id":{{json $n.NetworkID}}}',
  '"id":{{json $n.NetworkID}},"aliases":{{json $n.Aliases}}}'
);
const SOURCE_BIND_CONTAINER_FORMAT = formats.container.inspect.replace(
  '{{$name := ""}}{{range $key, $value := $m}}{{if eq $key "Name"}}{{$name = $value}}{{end}}{{end}}{{json $name}}',
  '{{if eq $m.Type "bind"}}{{json (index $m "Name")}}{{else}}{{json $m.Name}}{{end}}'
);
if (
  CUSTOM_CONTAINER_NETWORK_FORMAT === formats.container.inspect ||
  SOURCE_BIND_CONTAINER_FORMAT === formats.container.inspect
) {
  throw new Error(
    "Legacy adoption inspection format is invalid; values omitted."
  );
}
type Kind = keyof typeof formats;
type Probe = (args: readonly string[]) => Promise<string>;
type Inventory = {
  readonly id: string;
  readonly name: string;
  readonly project: string;
};
type Code =
  | "E_LEGACY_COMPOSE_BINDING_INPUT"
  | "E_LEGACY_COMPOSE_BINDING_UNSUPPORTED"
  | "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  | "E_LEGACY_COMPOSE_BINDING_CHANGED"
  | "E_LEGACY_COMPOSE_BINDING_TIMEOUT"
  | "E_LEGACY_COMPOSE_BINDING_PROBE"
  | "E_LEGACY_COMPOSE_BINDING_CANCELLED";

/** Fixed redacted failures never retain authored source, daemon output or abort reasons. */
export class LegacyComposeAdoptionBindingError extends Error {
  readonly code: Code;
  readonly previewReason?:
    | typeof UNROUTED_STORAGE_CODE
    | "unsafe_adoption_directory_mode";
  constructor(
    code: Code,
    previewReason?: LegacyComposeAdoptionBindingError["previewReason"]
  ) {
    super(
      {
        E_LEGACY_COMPOSE_BINDING_INPUT:
          "Legacy Compose binding inputs are invalid, unsafe or changed; values omitted.",
        E_LEGACY_COMPOSE_BINDING_UNSUPPORTED:
          "Legacy Compose binding mapping is unsupported; values omitted.",
        E_LEGACY_COMPOSE_BINDING_IDENTITY:
          "Existing legacy Compose resource identities could not be verified; values omitted.",
        E_LEGACY_COMPOSE_BINDING_CHANGED:
          "Legacy Compose binding changed after acquisition; values omitted.",
        E_LEGACY_COMPOSE_BINDING_TIMEOUT:
          "Legacy Compose binding inspection timed out; values omitted.",
        E_LEGACY_COMPOSE_BINDING_PROBE:
          "Legacy Compose binding inspection failed or exceeded its I/O budget; values omitted.",
        E_LEGACY_COMPOSE_BINDING_CANCELLED:
          "Legacy Compose binding inspection was cancelled; values omitted.",
      }[code]
    );
    this.name = "LegacyComposeAdoptionBindingError";
    this.code = code;
    if (previewReason) {
      this.previewReason = previewReason;
    }
  }
}
function refuse(code: Code = "E_LEGACY_COMPOSE_BINDING_IDENTITY"): never {
  throw new LegacyComposeAdoptionBindingError(code);
}
function requireValue(value: unknown): asserts value {
  if (!value) {
    refuse();
  }
}
function cancelled(signal?: AbortSignal) {
  if (signal?.aborted) {
    refuse("E_LEGACY_COMPOSE_BINDING_CANCELLED");
  }
}
function keys(row: Record<string, unknown>, expected: readonly string[]) {
  requireValue(Object.keys(row).sort().join() === [...expected].sort().join());
}
function lines(text: string): Record<string, unknown>[] {
  if (!text.trim()) {
    return [];
  }
  return text
    .trim()
    .split("\n")
    .map((line) => {
      const value: unknown = JSON.parse(line);
      requireValue(isRecord(value));
      return value;
    });
}
function emptyNative(value: unknown) {
  return value === "" || value === null;
}
function timestamp(value: unknown): value is string {
  return (
    typeof value === "string" &&
    TIME.test(value) &&
    Number.isFinite(Date.parse(value))
  );
}
function absolute(value: unknown): value is string {
  return (
    typeof value === "string" && value.startsWith("/") && !value.includes("\0")
  );
}
function routing() {
  return ROUTING.map((key) => process.env[key]);
}
/** Validate before any checkout reads. An empty root must never select cwd. */
export function selectLegacyComposeAdoption(value: unknown) {
  if (!isRecord(value)) {
    refuse("E_LEGACY_COMPOSE_BINDING_INPUT");
  }
  const projectRoot = value.projectRoot;
  const signal = value.signal;
  if (
    typeof projectRoot !== "string" ||
    !projectRoot.length ||
    projectRoot.includes("\0") ||
    (signal !== undefined && !(signal instanceof AbortSignal))
  ) {
    refuse("E_LEGACY_COMPOSE_BINDING_INPUT");
  }
  return { root: resolve(projectRoot), signal };
}

async function inventory(opts: {
  readonly kind: Kind;
  readonly probe: Probe;
  readonly intent: LegacyComposeStorageIntent;
}): Promise<Inventory[]> {
  const { kind, probe, intent } = opts;
  const output = await probe([
    kind,
    "ls",
    ...(kind === "container" ? ["--all"] : []),
    ...(kind === "volume" ? [] : ["--no-trunc"]),
    "--format",
    formats[kind].list,
  ]);
  const expected = {
    volume: intent.volumes.map((volume) => volume.name),
    network: intent.ownedNetworks
      ? intent.ownedNetworks.networks.map((network) => network.name)
      : [intent.ownedNetwork?.name ?? `${intent.composeProject}_default`],
    container: intent.services.map(
      (service) => `${intent.composeProject}-${service}-1`
    ),
  }[kind];
  const ids = new Set<string>();
  const selected: Inventory[] = [];
  for (const row of lines(output)) {
    keys(row, ["id", "name", "project"]);
    requireValue(
      typeof row.id === "string" &&
        typeof row.name === "string" &&
        typeof row.project === "string"
    );
    requireValue(kind === "volume" ? row.id === row.name : ID.test(row.id));
    requireValue(!ids.has(row.id));
    ids.add(row.id);
    if (row.project === intent.composeProject || expected.includes(row.name)) {
      requireValue(
        NAME.test(row.name) && row.project === intent.composeProject
      );
      selected.push({ id: row.id, name: row.name, project: row.project });
    }
  }
  return selected.sort((a, b) => a.id.localeCompare(b.id));
}

async function inspect(opts: {
  readonly kind: Kind;
  readonly probe: Probe;
  readonly resources: readonly Inventory[];
  readonly project: string;
  readonly ownedNetwork?: boolean;
  readonly sourceBinds?: boolean;
}) {
  const rows: Record<string, unknown>[] = [];
  let format: string = formats[opts.kind].inspect;
  if (opts.kind === "container" && opts.sourceBinds) {
    format = SOURCE_BIND_CONTAINER_FORMAT;
  } else if (opts.kind === "container" && opts.ownedNetwork) {
    format = CUSTOM_CONTAINER_NETWORK_FORMAT;
  }
  if (opts.kind === "container") {
    for (const { resource, row } of await inspectNativeComposeContainers({
      resources: opts.resources,
      format,
      probe: opts.probe,
      refuse,
    })) {
      requireValue(
        row.name === `/${resource.name}` &&
          row.project === opts.project &&
          emptyNative(row.native)
      );
      rows.push(row);
    }
  } else {
    for (const resource of opts.resources) {
      const output = lines(
        await opts.probe([
          opts.kind,
          "inspect",
          "--format",
          format,
          resource.id,
        ])
      );
      requireValue(output.length === 1);
      const row = output[0];
      requireValue(
        row &&
          row.id === resource.id &&
          row.name === resource.name &&
          row.project === opts.project &&
          emptyNative(row.native)
      );
      rows.push(row);
    }
  }
  return rows;
}
export type LegacyComposeVerifiedVolume = {
  readonly storage: string;
  readonly name: string;
  readonly createdAt: string;
  readonly mountpoint: string;
};
export type LegacyComposeVerifiedContainer = {
  readonly id: string;
  readonly name: string;
  readonly service: string;
};
type LegacyComposeVerifiedBindingBase = {
  readonly projectRoot: string;
  readonly composeFile: string;
  readonly composeProject: string;
  readonly engineId: string;
  readonly containers: readonly LegacyComposeVerifiedContainer[];
  readonly volumes: readonly LegacyComposeVerifiedVolume[];
  readonly mounts: LegacyComposeStorageIntent["mounts"];
};
type LegacyComposeVerifiedNetwork = {
  readonly id: string;
  readonly name: string;
  readonly createdAt: string;
  readonly logical: string;
  readonly internal: boolean;
};
type LegacyComposeOriginalNetwork = {
  readonly id: string;
  readonly name: string;
  readonly createdAt: string;
  readonly logical?: string;
  readonly internal?: boolean;
};
export type LegacyComposeVerifiedBinding = LegacyComposeVerifiedBindingBase &
  (
    | {
        readonly binding_version: 12;
        readonly sourceBinds: LegacyComposeSourceBindIntent["sourceBinds"];
        readonly network: LegacyComposeOriginalNetwork;
      }
    | {
        readonly binding_version: 1 | 3;
        readonly network: LegacyComposeOriginalNetwork;
      }
    | {
        readonly binding_version: 2 | 4;
        readonly composeFiles: readonly string[];
        readonly network: LegacyComposeOriginalNetwork;
      }
    | {
        readonly binding_version: 5;
        readonly networks: readonly LegacyComposeVerifiedNetwork[];
      }
    | {
        readonly binding_version: 6;
        readonly composeFiles: readonly string[];
        readonly networks: readonly LegacyComposeVerifiedNetwork[];
      }
    | {
        readonly binding_version: 14;
        readonly composeFiles: readonly string[];
        readonly network: LegacyComposeOriginalNetwork;
        readonly routing: LegacyComposeRetainedRoutingProof;
      }
    | {
        readonly binding_version: 13;
        readonly composeFiles: readonly string[];
        readonly network: LegacyComposeOriginalNetwork;
      }
  );

type ProjectedPreparation = Pick<
  Awaited<ReturnType<LegacyComposeAdoptionProjection["resolve"]>>,
  | "candidate"
  | "composeFiles"
  | "composeEnv"
  | "metadata"
  | "projectionProof"
  | "localFields"
>;

/** Canonical ordered owner paths only; observations cannot introduce caller-selected override authority. */
function canonicalComposeFiles(
  root: string,
  files?: readonly string[],
  selectedBranch?: string
): readonly string[] {
  const base = resolve(root, ".hack/docker-compose.yml");
  if (files === undefined) {
    requireValue(selectedBranch === undefined);
    return [base];
  }
  if (selectedBranch) {
    const selected = resolve(
      root,
      `.hack/.branch/compose.${selectedBranch}.runtime.override.yml`
    );
    requireValue(JSON.stringify(files) === JSON.stringify([base, selected]));
    return [...files];
  }
  // `hack up` passes Hack's internal override (kept in Hack's home) between
  // the project's file and the generated runtime override.
  const allowed = [
    base,
    legacyAdoptionInternalOverridePath(root),
    resolve(root, ".hack/.internal/compose.runtime.override.yml"),
    resolve(root, ".hack/.internal/compose.env.override.yml"),
  ];
  requireValue(
    Array.isArray(files) &&
      files.length > 0 &&
      files.length <= allowed.length &&
      files[0] === base
  );
  requireValue(
    JSON.stringify(files) ===
      JSON.stringify(allowed.filter((file) => files.includes(file)))
  );
  return [...files];
}
function volumeRows(
  rows: readonly Record<string, unknown>[],
  intent: LegacyComposeStorageIntent
): LegacyComposeVerifiedVolume[] {
  requireValue(rows.length === intent.volumes.length);
  return rows
    .map((row) => {
      keys(row, [
        "id",
        "name",
        "project",
        "native",
        "storage",
        "createdAt",
        "driver",
        "scope",
        "mountpoint",
        "options",
      ]);
      const expected = intent.volumes.find(
        (volume) => volume.name === row.name
      );
      requireValue(
        expected &&
          row.storage === expected.storage &&
          row.driver === "local" &&
          row.scope === "local" &&
          (row.options === null ||
            (isRecord(row.options) && Object.keys(row.options).length === 0)) &&
          timestamp(row.createdAt) &&
          absolute(row.mountpoint)
      );
      return {
        storage: expected.storage,
        name: expected.name,
        createdAt: row.createdAt,
        mountpoint: row.mountpoint,
      };
    })
    .sort((a, b) => a.storage.localeCompare(b.storage));
}
type TrustMounts = ReturnType<typeof resolveHackInternalTrustMounts>;
/** Which of Hack's own trust mounts a container carries. */
type CarriedTrustMounts = "none" | "ca" | "ca+bundle";
/**
 * Splits off the mounts `hack up` adds through its internal override once the
 * local CA is exported (HACK-2982): the CA, and the trust bundle only together
 * with it, each a read-only bind of the file in Hack's home at its one fixed
 * target. `trust` is set only when the verified file list holds that override.
 * A mount at one of the two targets with another source, type or write access
 * refuses; a mount anywhere else stays with the project's own mounts, where an
 * unexpected one refuses as before.
 */
function splitTrustMounts(
  mounts: readonly unknown[],
  trust: TrustMounts | undefined
): { readonly rest: readonly unknown[]; readonly carried: CarriedTrustMounts } {
  if (!trust) {
    return { rest: mounts, carried: "none" };
  }
  const rest: unknown[] = [];
  const carried = new Set<"ca" | "bundle">();
  for (const item of mounts) {
    requireValue(isRecord(item));
    let kind: "ca" | "bundle" | null = null;
    if (item.target === trust.ca.target) {
      kind = "ca";
    } else if (item.target === trust.bundle.target) {
      kind = "bundle";
    }
    if (kind === null) {
      rest.push(item);
      continue;
    }
    keys(item, ["type", "name", "source", "target", "rw"]);
    requireValue(
      item.type === "bind" &&
        emptyNative(item.name) &&
        item.source === trust[kind].source &&
        item.rw === false &&
        !carried.has(kind)
    );
    carried.add(kind);
  }
  requireValue(carried.has("ca") || !carried.has("bundle"));
  if (!carried.has("ca")) {
    return { rest, carried: "none" };
  }
  return { rest, carried: carried.has("bundle") ? "ca+bundle" : "ca" };
}
function containerMounts(
  row: Record<string, unknown>,
  opts: {
    readonly service: string;
    readonly intent: LegacyComposeStorageIntent;
    readonly volumes: readonly LegacyComposeVerifiedVolume[];
    readonly root: string;
    readonly fileCandidate?: unknown;
    readonly sourceBinds?: LegacyComposeSourceBindIntent["sourceBinds"];
    readonly trust?: TrustMounts;
  }
): CarriedTrustMounts {
  requireValue(Array.isArray(row.mounts));
  const { rest: mounts, carried } = splitTrustMounts(row.mounts, opts.trust);
  const expected = opts.intent.mounts.filter(
    (mount) => mount.service === opts.service
  );
  const sources =
    opts.sourceBinds?.filter((mount) => mount.service === opts.service) ?? [];
  const files =
    opts.fileCandidate === undefined
      ? []
      : legacyComposeRetainedFileGrants(opts.fileCandidate).filter(
          (grant) => grant.service === opts.service
        );
  requireValue(!(sources.length && files.length));
  requireValue(
    mounts.length === expected.length + sources.length + files.length
  );
  const targets = new Set<string>();
  for (const item of mounts) {
    requireValue(isRecord(item));
    keys(item, ["type", "name", "source", "target", "rw"]);
    const source = sources.find((entry) => entry.target === item.target);
    if (source) {
      requireValue(
        opts.root &&
          item.type === "bind" &&
          emptyNative(item.name) &&
          item.source === resolve(opts.root, source.source) &&
          item.rw === !source.readOnly &&
          typeof item.target === "string" &&
          !targets.has(item.target)
      );
      targets.add(item.target);
      continue;
    }
    const mount = expected.find((entry) => entry.target === item.target);
    const volume = opts.volumes.find(
      (entry) => entry.storage === mount?.storage
    );
    const file = files.find((grant) => grant.target === item.target);
    requireValue(typeof item.target === "string" && !targets.has(item.target));
    if (file) {
      requireValue(
        !mount &&
          item.type === "bind" &&
          item.name === "" &&
          item.source === resolve(opts.root, file.file) &&
          item.rw === false
      );
      targets.add(item.target);
      continue;
    }
    requireValue(
      mount &&
        volume &&
        item.type === "volume" &&
        item.name === volume.name &&
        item.source === volume.mountpoint &&
        item.rw === !mount.readOnly &&
        typeof item.target === "string" &&
        !targets.has(item.target)
    );
    targets.add(item.target);
  }
  return carried;
}
function containerRows(
  rows: readonly Record<string, unknown>[],
  opts: {
    readonly root: string;
    readonly intent: LegacyComposeStorageIntent;
    readonly volumes: readonly LegacyComposeVerifiedVolume[];
    readonly network?: { readonly name: string; readonly id: string };
    readonly networks?: readonly LegacyComposeVerifiedNetwork[];
    readonly fileCandidate?: unknown;
    readonly ingress?: NativeComposeIngressBinding;
    readonly sourceBinds?: LegacyComposeSourceBindIntent["sourceBinds"];
    readonly trust?: TrustMounts;
  }
): LegacyComposeVerifiedContainer[] {
  requireValue(rows.length === opts.intent.services.length);
  const services = new Set<string>();
  // `hack up` writes the same trust mounts for every service, so one service
  // carrying them while another does not is not a state it leaves.
  const trustMounts = new Set<CarriedTrustMounts>();
  const uniformTrustMounts = (carried: CarriedTrustMounts) => {
    trustMounts.add(carried);
    requireValue(trustMounts.size === 1);
  };
  return rows
    .map((row) => {
      keys(row, [
        "id",
        "name",
        "project",
        "native",
        "service",
        "number",
        "oneoff",
        "running",
        "workingDir",
        "configFiles",
        "mounts",
        "networks",
      ]);
      requireValue(
        typeof row.service === "string" &&
          opts.intent.services.includes(row.service) &&
          !services.has(row.service) &&
          row.number === "1" &&
          (row.oneoff === "False" || row.oneoff === "false") &&
          typeof row.running === "boolean" &&
          row.workingDir === resolve(opts.root, ".hack") &&
          typeof row.id === "string" &&
          ID.test(row.id) &&
          typeof row.name === "string"
      );
      if (opts.intent.ownedNetwork || opts.intent.ownedNetworks) {
        requireValue(
          row.name === `/${opts.intent.composeProject}-${row.service}-1`
        );
      }
      services.add(row.service);
      uniformTrustMounts(
        containerMounts(row, {
          root: opts.root,
          sourceBinds: opts.sourceBinds,
          service: row.service,
          intent: opts.intent,
          volumes: opts.volumes,
          trust: opts.trust,
          ...(opts.fileCandidate === undefined
            ? {}
            : { fileCandidate: opts.fileCandidate }),
        })
      );
      if (opts.intent.ownedNetworks) {
        const verifiedNetworks = opts.networks;
        const configured = opts.intent.ownedNetworks.attachments.find(
          (entry) => entry.service === row.service
        );
        requireValue(
          configured &&
            Array.isArray(row.networks) &&
            row.networks.length === configured.networks.length &&
            verifiedNetworks?.length === 2
        );
        const observedNames = new Set<string>();
        for (const item of row.networks) {
          requireValue(isRecord(item));
          keys(item, ["name", "id", "aliases"]);
          requireValue(
            typeof item.name === "string" && !observedNames.has(item.name)
          );
          observedNames.add(item.name);
          const verified = verifiedNetworks.find(
            (entry) => entry.name === item.name
          );
          const declared = configured.networks.find(
            (entry) => entry.logical === verified?.logical
          );
          requireValue(verified && declared && item.id === verified.id);
          const expected = [
            `${opts.intent.composeProject}-${row.service}-1`,
            row.service,
            ...declared.aliases,
          ].sort();
          const actual = item.aliases;
          requireValue(
            (Array.isArray(actual) &&
              actual.every(
                (alias) => typeof alias === "string" && NAME.test(alias)
              ) &&
              new Set(actual).size === actual.length &&
              JSON.stringify([...actual].sort()) ===
                JSON.stringify(expected)) ||
              (!row.running &&
                (actual === null ||
                  (Array.isArray(actual) && actual.length === 0)))
          );
        }
        return { id: row.id, name: row.name.slice(1), service: row.service };
      }
      requireValue(Array.isArray(row.networks));
      const routed =
        opts.intent.routing?.routes.some(
          (route) => route.service === row.service
        ) === true;
      if (opts.intent.routing) {
        requireValue(
          opts.ingress &&
            !opts.intent.ownedNetwork &&
            !opts.intent.ownedNetworks &&
            row.networks.length === (routed ? 2 : 1)
        );
        const shared = row.networks.filter(
          (item) => isRecord(item) && item.name === DEFAULT_INGRESS_NETWORK
        );
        requireValue(routed ? shared.length === 1 : shared.length === 0);
        if (routed) {
          const item = shared[0];
          requireValue(isRecord(item));
          keys(item, ["id", "name"]);
          requireValue(item.id === opts.ingress.networkId);
        }
      } else {
        requireValue(row.networks.length === 1);
      }
      const local = row.networks.filter(
        (item) => !isRecord(item) || item.name !== DEFAULT_INGRESS_NETWORK
      );
      requireValue(local.length === 1);
      const network = local[0];
      requireValue(isRecord(network));
      keys(
        network,
        opts.intent.ownedNetwork ? ["name", "id", "aliases"] : ["name", "id"]
      );
      requireValue(
        opts.network &&
          network.name === opts.network.name &&
          network.id === opts.network.id
      );
      if (opts.intent.ownedNetwork) {
        const configured = opts.intent.ownedNetwork.attachments.find(
          (entry) => entry.service === row.service
        );
        requireValue(configured);
        const expected = [
          `${opts.intent.composeProject}-${row.service}-1`,
          row.service,
          ...configured.aliases,
        ].sort();
        const actual = network.aliases;
        requireValue(
          (Array.isArray(actual) &&
            actual.every(
              (alias) => typeof alias === "string" && NAME.test(alias)
            ) &&
            new Set(actual).size === actual.length &&
            JSON.stringify([...actual].sort()) === JSON.stringify(expected)) ||
            (!row.running &&
              (actual === null ||
                (Array.isArray(actual) && actual.length === 0)))
        );
      }
      return { id: row.id, name: row.name.slice(1), service: row.service };
    })
    .sort((a, b) => a.service.localeCompare(b.service));
}

/**
 * Keep the canonical ordered files and their runtime hash proof. Only the
 * final generated env entry can be equivalent by alias or empty omission.
 */
async function assertContainerComposeFiles(opts: {
  readonly root: string;
  readonly composeFiles: readonly string[];
  readonly facts: readonly Record<string, unknown>[];
  readonly releasedReferenceDigest?: string;
}): Promise<void> {
  const { composeFiles, facts } = opts;
  const canonical = composeFiles.join(",");
  const alternatives = new Set(facts.map((row) => row.configFiles));
  alternatives.delete(canonical);
  if (alternatives.size === 0) {
    return;
  }
  const projectDir = resolve(opts.root, ".hack");
  requireValue(composeFiles.at(-1) === composeEnvOverridePath({ projectDir }));
  const withoutEnv = composeFiles.slice(0, -1).join(",");
  const prefix = `${withoutEnv},`;
  for (const label of alternatives) {
    requireValue(
      typeof label === "string" &&
        (label === withoutEnv || label.startsWith(prefix))
    );
    requireValue(
      await isEquivalentRetainedComposeEnvOverride({
        projectDir,
        observedPath:
          label === withoutEnv ? undefined : label.slice(prefix.length),
        releasedReferenceDigest: opts.releasedReferenceDigest,
      })
    );
  }
}

/**
 * Split a bridge's `.Containers` keys into container IDs and a transient flag.
 * A placeholder is never attributed, admitted or retained: it only marks this
 * bridge read as mid-transition so the caller re-observes under its original
 * deadline. Any other non-ID key, or a duplicate, refuses as before.
 */
function bridgeMembers(value: unknown): {
  readonly ids: readonly string[];
  readonly transient: boolean;
} {
  requireValue(
    Array.isArray(value) &&
      value.every(
        (key) =>
          typeof key === "string" &&
          (ID.test(key) || ENDPOINT_PLACEHOLDER.test(key))
      ) &&
      new Set(value).size === value.length
  );
  const ids = value.filter((key: string) => ID.test(key));
  return { ids, transient: ids.length !== value.length };
}
function networkRow(
  rows: readonly Record<string, unknown>[],
  intent: LegacyComposeStorageIntent
) {
  requireValue(rows.length === 1);
  const row = rows[0];
  requireValue(row);
  keys(row, [
    "id",
    "name",
    "project",
    "native",
    "logical",
    "createdAt",
    "driver",
    "scope",
    "internal",
    "containers",
  ]);
  requireValue(
    typeof row.id === "string" &&
      ID.test(row.id) &&
      row.name ===
        (intent.ownedNetwork?.name ?? `${intent.composeProject}_default`) &&
      row.logical === (intent.ownedNetwork?.logical ?? "default") &&
      timestamp(row.createdAt) &&
      row.driver === "bridge" &&
      row.scope === "local" &&
      row.internal === (intent.ownedNetwork?.internal ?? false)
  );
  const members = bridgeMembers(row.containers);
  return {
    network: {
      id: row.id,
      name: row.name,
      createdAt: row.createdAt,
      ...(intent.ownedNetwork
        ? {
            logical: intent.ownedNetwork.logical,
            internal: intent.ownedNetwork.internal,
          }
        : {}),
    },
    containerIds: members.ids,
    transient: members.transient,
  };
}
function pluralNetworkRows(
  rows: readonly Record<string, unknown>[],
  intent: LegacyComposeStorageIntent
): {
  readonly networks: readonly LegacyComposeVerifiedNetwork[];
  readonly members: ReadonlyMap<string, readonly string[]>;
  readonly transient: boolean;
} {
  let transient = false;
  const declared = intent.ownedNetworks?.networks;
  requireValue(declared && declared.length === 2 && rows.length === 2);
  requireValue(
    new Set(declared.map((network) => network.logical)).size === 2 &&
      new Set(declared.map((network) => network.name)).size === 2 &&
      declared.every(
        (network) =>
          typeof network.logical === "string" &&
          typeof network.name === "string" &&
          typeof network.internal === "boolean"
      )
  );
  const ids = new Set<string>();
  const names = new Set<string>();
  const members = new Map<string, readonly string[]>();
  const networks = rows
    .map((row) => {
      keys(row, [
        "id",
        "name",
        "project",
        "native",
        "logical",
        "createdAt",
        "driver",
        "scope",
        "internal",
        "containers",
      ]);
      const expected = declared.find((network) => network.name === row.name);
      const id = row.id;
      const rowMembers = bridgeMembers(row.containers);
      transient ||= rowMembers.transient;
      requireValue(
        expected &&
          typeof id === "string" &&
          ID.test(id) &&
          !ids.has(id) &&
          !names.has(expected.name) &&
          row.logical === expected.logical &&
          row.internal === expected.internal &&
          row.driver === "bridge" &&
          row.scope === "local" &&
          timestamp(row.createdAt)
      );
      ids.add(id);
      names.add(expected.name);
      members.set(expected.logical, [...rowMembers.ids].sort());
      return {
        id,
        name: expected.name,
        createdAt: row.createdAt,
        logical: expected.logical,
        internal: expected.internal,
      };
    })
    .sort((a, b) => a.logical.localeCompare(b.logical));
  return { networks, members, transient };
}
async function engine(probe: Probe) {
  const rows = lines(
    await probe([
      "info",
      "--format",
      '{"id":{{json .ID}},"os":{{json .OSType}}}',
    ])
  );
  requireValue(rows.length === 1);
  const row = rows[0];
  requireValue(row);
  keys(row, ["id", "os"]);
  requireValue(
    typeof row.id === "string" && ENGINE_ID.test(row.id) && row.os === "linux"
  );
  return row.id;
}
/**
 * Private read-only observation reused by the durable adoption owner. It grants
 * no mutation authority: that owner must first validate its saved source/binding
 * anchors and compare every returned fact to the original verified acquisition.
 */
export async function inspectLegacyComposeAdoptionResources(opts: {
  readonly root: string;
  readonly intent: LegacyComposeStorageIntent;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
  readonly composeFiles?: readonly string[];
  readonly releasedReferenceDigest?: string;
  readonly selectedBranch?: string;
}): Promise<LegacyComposeVerifiedBinding> {
  return await inspectResources(opts);
}

/** Separate read-only directory family; no caller-selected source can grant a mutation capability. */
export async function inspectLegacyComposeSourceBindResources(opts: {
  readonly root: string;
  readonly intent: LegacyComposeSourceBindIntent;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
}): Promise<LegacyComposeVerifiedBinding> {
  requireValue(
    opts.intent.sourceBinds.length > 0 &&
      !(opts.intent.ownedNetwork || opts.intent.ownedNetworks)
  );
  return await inspectResources(opts, opts.intent.sourceBinds);
}

/** Read-only proof of exact original host-file binds, never VM delivery or source-bind authority. */
export async function inspectLegacyComposeRetainedFileResources(opts: {
  readonly root: string;
  readonly intent: LegacyComposeStorageIntent;
  readonly candidate: unknown;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
}): Promise<LegacyComposeVerifiedBinding> {
  legacyComposeRetainedFileGrants(opts.candidate);
  requireValue(
    !(
      opts.intent.ownedNetwork ||
      opts.intent.ownedNetworks ||
      opts.intent.routing
    )
  );
  return await inspectResources({ ...opts, fileCandidate: opts.candidate });
}

async function inspectResources(
  opts: {
    readonly root: string;
    readonly intent: LegacyComposeStorageIntent;
    readonly signal?: AbortSignal;
    readonly timeoutMs?: number;
    readonly composeFiles?: readonly string[];
    readonly releasedReferenceDigest?: string;
    readonly selectedBranch?: string;
    readonly fileCandidate?: unknown;
  },
  sourceBinds?: LegacyComposeSourceBindIntent["sourceBinds"]
): Promise<LegacyComposeVerifiedBinding> {
  requireValue(
    !(
      opts.fileCandidate !== undefined &&
      (sourceBinds ||
        opts.selectedBranch ||
        opts.composeFiles ||
        opts.intent.routing)
    )
  );
  const composeFiles = canonicalComposeFiles(
    opts.root,
    opts.composeFiles,
    opts.selectedBranch
  );
  requireValue(
    !(
      opts.selectedBranch &&
      (sourceBinds || opts.intent.ownedNetwork || opts.intent.ownedNetworks)
    )
  );
  requireValue(!(opts.intent.ownedNetwork && opts.intent.ownedNetworks));
  // Hack's trust mounts come from its internal override, so only a verified
  // file list that holds that override admits them.
  const trust = composeFiles.includes(
    legacyAdoptionInternalOverridePath(opts.root)
  )
    ? resolveHackInternalTrustMounts()
    : undefined;
  const probe = createNativeComposeProbe(opts);
  const engineId = await engine(probe);
  const selected = {
    container: await inventory({
      kind: "container",
      probe,
      intent: opts.intent,
    }),
    volume: await inventory({ kind: "volume", probe, intent: opts.intent }),
    network: await inventory({ kind: "network", probe, intent: opts.intent }),
  };
  const volumes = volumeRows(
    await inspect({
      kind: "volume",
      probe,
      resources: selected.volume,
      project: opts.intent.composeProject,
    }),
    opts.intent
  );
  const selectedIds = new Set(selected.container.map((row) => row.id));
  const readNetwork = async () => {
    const facts = await inspect({
      kind: "network",
      probe,
      resources: selected.network,
      project: opts.intent.composeProject,
    });
    const plural = opts.intent.ownedNetworks
      ? pluralNetworkRows(facts, opts.intent)
      : undefined;
    const single = plural ? undefined : networkRow(facts, opts.intent);
    // A foreign endpoint never earns a retry, including in a discarded scan.
    if (plural) {
      for (const [logical, members] of plural.members) {
        const allowedNames = new Set(
          opts.intent.ownedNetworks?.attachments
            .filter((entry) =>
              entry.networks.some((attached) => attached.logical === logical)
            )
            .map((entry) => `${opts.intent.composeProject}-${entry.service}-1`)
        );
        const allowedIds = new Set(
          selected.container
            .filter((row) => allowedNames.has(row.name))
            .map((row) => row.id)
        );
        requireValue(members.every((id) => allowedIds.has(id)));
      }
    } else {
      requireValue(
        single?.containerIds.every(
          (id) => typeof id === "string" && selectedIds.has(id)
        )
      );
    }
    return {
      plural,
      single,
      transient: plural?.transient === true || single?.transient === true,
    };
  };
  // The first bridge read only fixes identity and refuses foreign members; the
  // loop below always re-reads, so a placeholder here needs no extra scan.
  let { plural, single } = await readNetwork();
  const networkIdentity = JSON.stringify(plural?.networks ?? single?.network);
  let ingress: NativeComposeIngressBinding | undefined;
  const readContainers = async () => {
    const facts = await inspect({
      kind: "container",
      probe,
      resources: selected.container,
      project: opts.intent.composeProject,
      ownedNetwork:
        opts.intent.ownedNetwork !== undefined ||
        opts.intent.ownedNetworks !== undefined,
      sourceBinds: sourceBinds !== undefined,
    });
    // Retain the original routed observation after the first container read.
    // The complete routing proof below rechecks this same ingress incarnation.
    if (opts.intent.routing && ingress === undefined) {
      ingress = await observeNativeComposeIngress({ signal: opts.signal });
      requireValue(ingress.engineId === engineId);
    }
    await assertContainerComposeFiles({
      root: opts.root,
      composeFiles,
      facts,
      releasedReferenceDigest: opts.releasedReferenceDigest,
    });
    const containers = containerRows(facts, {
      ...opts,
      volumes,
      network: single?.network,
      networks: plural?.networks,
      ingress,
      sourceBinds,
      trust,
    });
    return { facts, containers };
  };
  let before = await readContainers();
  const containerIdentity = JSON.stringify(before.containers);
  let containerFacts: readonly Record<string, unknown>[];
  let containers: LegacyComposeVerifiedContainer[];
  for (;;) {
    let transient: boolean;
    ({ plural, single, transient } = await readNetwork());
    requireValue(
      JSON.stringify(plural?.networks ?? single?.network) === networkIdentity
    );
    const after = await readContainers();
    // Both scans validate all labels, mounts and configured attachments against
    // the same originals. Only running state and a sandbox-less endpoint
    // placeholder are transient; stopped aliases may be absent under the
    // existing contract. No completion authority is granted.
    requireValue(JSON.stringify(after.containers) === containerIdentity);
    if (
      transient ||
      JSON.stringify(before.facts.map((row) => [row.id, row.running])) !==
        JSON.stringify(after.facts.map((row) => [row.id, row.running]))
    ) {
      // Reuse this aggregate probe's original deadline and output allowance.
      // Never accept mixed membership, reset a timer, or retry an identity error.
      before = after;
      continue;
    }
    containerFacts = after.facts;
    containers = after.containers;
    break;
  }
  // Docker drops stopped endpoints from network inspection. Each original must
  // still configure every declared NetworkID; live members are exact per bridge.
  if (plural) {
    for (const network of plural.networks) {
      const members = plural.members.get(network.logical);
      requireValue(members);
      const expected = containerFacts
        .filter(
          (container) =>
            container.running &&
            opts.intent.ownedNetworks?.attachments.some(
              (entry) =>
                entry.service === container.service &&
                entry.networks.some(
                  (attached) => attached.logical === network.logical
                )
            )
        )
        .map((container) => container.id)
        .sort();
      requireValue(JSON.stringify(members) === JSON.stringify(expected));
    }
  } else {
    requireValue(single);
    requireValue(
      JSON.stringify([...single.containerIds].sort()) ===
        JSON.stringify(
          containerFacts
            .filter((container) => container.running)
            .map((container) => container.id)
            .sort()
        )
    );
  }
  requireValue(
    JSON.stringify(
      volumeRows(
        await inspect({
          kind: "volume",
          probe,
          resources: selected.volume,
          project: opts.intent.composeProject,
        }),
        opts.intent
      )
    ) === JSON.stringify(volumes)
  );
  for (const kind of ["container", "volume", "network"] as const) {
    requireValue(
      JSON.stringify(await inventory({ kind, probe, intent: opts.intent })) ===
        JSON.stringify(selected[kind])
    );
  }
  requireValue((await engine(probe)) === engineId);
  const common = {
    projectRoot: opts.root,
    composeFile: resolve(opts.root, ".hack/docker-compose.yml"),
    composeProject: opts.intent.composeProject,
    engineId,
    containers,
    volumes,
    mounts: opts.intent.mounts,
  };
  if (plural) {
    return opts.composeFiles
      ? {
          ...common,
          binding_version: 6 as const,
          composeFiles: Object.freeze(composeFiles),
          networks: plural.networks,
        }
      : {
          ...common,
          binding_version: 5 as const,
          networks: plural.networks,
        };
  }
  requireValue(single);
  if (opts.intent.routing) {
    requireValue(
      !(
        plural ||
        sourceBinds ||
        opts.selectedBranch ||
        opts.intent.ownedNetwork ||
        opts.intent.ownedNetworks
      ) && ingress
    );
    const routing = await inspectLegacyComposeRetainedRouting({
      binding: common,
      routing: opts.intent.routing,
      signal: opts.signal,
      timeoutMs: opts.timeoutMs,
    });
    requireValue(JSON.stringify(routing.ingress) === JSON.stringify(ingress));
    return {
      ...common,
      binding_version: 14,
      composeFiles: Object.freeze(composeFiles),
      network: single.network,
      routing,
    };
  }
  if (sourceBinds) {
    requireValue(
      !(
        opts.composeFiles ||
        opts.selectedBranch ||
        opts.intent.ownedNetwork ||
        opts.intent.ownedNetworks
      )
    );
    return {
      ...common,
      binding_version: 12,
      sourceBinds,
      network: single.network,
    };
  }
  let bindingShape:
    | { binding_version: 13; composeFiles: readonly string[] }
    | { binding_version: 2 | 4; composeFiles: readonly string[] }
    | { binding_version: 1 | 3 };
  if (opts.selectedBranch) {
    bindingShape = {
      binding_version: 13,
      composeFiles: Object.freeze(composeFiles),
    };
  } else if (opts.composeFiles) {
    bindingShape = {
      binding_version: opts.intent.ownedNetwork ? 4 : 2,
      composeFiles: Object.freeze(composeFiles),
    };
  } else {
    bindingShape = { binding_version: opts.intent.ownedNetwork ? 3 : 1 };
  }
  return {
    ...bindingShape,
    ...common,
    network: single.network,
  };
}
export type LegacyComposeAdoptionBinding = {
  readonly report: {
    readonly binding_version: LegacyComposeVerifiedBinding["binding_version"];
    readonly status: "verified";
    readonly adoption: "not_performed";
    readonly containers: number;
    readonly volumes: number;
  };
  readonly assertFresh: (opts: {
    readonly projectRoot: string;
    readonly signal?: AbortSignal;
  }) => Promise<void>;
  /**
   * The source, layout and projection part of `assertFresh`, with no engine
   * read. Only between two `assertFresh` calls (or one and a complete read of
   * the saved generation) with nothing but the caller's private writes between.
   */
  readonly assertSourceFresh: (opts: {
    readonly projectRoot: string;
    readonly signal?: AbortSignal;
  }) => Promise<void>;
  /** Private identity facts for a future explicit generation transition. Never report/log. */
  readonly resolveBinding: (opts: {
    readonly projectRoot: string;
    readonly signal?: AbortSignal;
  }) => Promise<LegacyComposeVerifiedBinding>;
  /**
   * Same bounded raw-source acquisition and binding, exclusively for private
   * durable preparation. A routed binding rechecks its sources here and takes
   * no second engine read: nothing ran since the baseline, and every caller
   * holds `assertFresh` before its first write or its verdict.
   */
  readonly resolvePreparationInputs: (opts: {
    readonly projectRoot: string;
    readonly signal?: AbortSignal;
  }) => Promise<{
    readonly configText: string;
    readonly composeText: string;
    readonly binding: LegacyComposeVerifiedBinding;
    readonly sourceFiles: {
      readonly config: NativeConfigImportSourceIdentity;
      readonly compose: NativeConfigImportSourceIdentity;
    };
    readonly branch?: LegacyComposeBranchProof;
    readonly projection?: Readonly<ProjectedPreparation>;
    readonly fileProof?: LegacyComposeRetainedFileProof;
    readonly sourceBindProof?: LegacyComposeSourceBindProof;
    readonly build?: {
      readonly source: LegacyComposeBuildSourceProof;
      readonly images: readonly LegacyComposeRetainedBuildImage[];
    };
  }>;
};

type PreparationInputs = Awaited<
  ReturnType<LegacyComposeAdoptionBinding["resolvePreparationInputs"]>
>;

/**
 * Preview and preparation must describe the same verified source mapping.
 * Pass the original inputs through. Their private source text is non-enumerable.
 */
export function mapLegacyComposePreparation(acquired: PreparationInputs) {
  // Versions 6, 10 and 11 require static authored bridges. Projected source
  // combinations need a separate selected owner, never a binding alias.
  if (
    acquired.binding.binding_version === 4 ||
    acquired.binding.binding_version === 6 ||
    (acquired.binding.binding_version === 13 &&
      (!acquired.branch ||
        acquired.build ||
        acquired.sourceBindProof ||
        acquired.projection)) ||
    ((acquired.binding.binding_version === 3 ||
      acquired.binding.binding_version === 5) &&
      acquired.projection)
  ) {
    return undefined;
  }
  if (acquired.fileProof) {
    return mapLegacyNativeRetainedFileStorage(acquired);
  }
  if (acquired.sourceBindProof) {
    return mapLegacyNativeRetainedSourceBind(acquired);
  }
  if (acquired.build) {
    return mapLegacyNativeRetainedBasicBuild(acquired);
  }
  if (acquired.branch) {
    return mapLegacyNativeBranchStorageAdoption(acquired);
  }
  return acquired.binding.binding_version === 14
    ? mapLegacyNativeRetainedRouting(acquired)
    : mapLegacyNativeStorageAdoption(acquired);
}

/** Check the same normalized candidate and binding before admitting either path. */
export function supportedLegacyComposePreparationPlan(
  acquired: PreparationInputs,
  candidateText: string
) {
  const candidate: unknown = JSON.parse(candidateText);
  const retainedPlan = legacyComposeRetainedPlan(candidate);
  if (
    (acquired.fileProof &&
      (acquired.binding.binding_version !== 1 ||
        acquired.projection ||
        acquired.branch ||
        acquired.build ||
        acquired.sourceBindProof ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (acquired.sourceBindProof &&
      (acquired.binding.binding_version !== 12 ||
        acquired.projection !== undefined ||
        acquired.build ||
        acquired.branch ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (acquired.build &&
      (acquired.binding.binding_version !== 1 ||
        acquired.projection !== undefined ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (retainedPlan.requiresV7 &&
      (acquired.projection ||
        acquired.binding.binding_version !== 1 ||
        !legacyComposeAdoptionCandidateSupported(candidate)))
  ) {
    return undefined;
  }
  if (acquired.binding.binding_version === 5 && retainedPlan.requiresV5) {
    return undefined;
  }
  if (acquired.branch && (retainedPlan.requiresV5 || retainedPlan.requiresV7)) {
    return undefined;
  }
  return retainedPlan;
}

function translate(error: unknown, signal?: AbortSignal): never {
  retainLegacyAdoptionLocalRefusal(error);
  cancelled(signal);
  if (error instanceof LegacyComposeAdoptionBindingError) {
    throw error;
  }
  if (isDirectoryModeRefusal(error)) {
    throw new LegacyComposeAdoptionBindingError(
      "E_LEGACY_COMPOSE_BINDING_INPUT",
      "unsafe_adoption_directory_mode"
    );
  }
  if (nativeComposeProbeFailure(error) === "timeout") {
    refuse("E_LEGACY_COMPOSE_BINDING_TIMEOUT");
  }
  if (error instanceof NativeComposeOwnershipError) {
    refuse(
      error.code === "E_NATIVE_COMPOSE_PROBE_CANCELLED"
        ? "E_LEGACY_COMPOSE_BINDING_CANCELLED"
        : "E_LEGACY_COMPOSE_BINDING_PROBE"
    );
  }
  refuse("E_LEGACY_COMPOSE_BINDING_INPUT");
}

/**
 * Read-only existing-instance prerequisite. Every declared local named volume
 * must already exist and be mounted by the exact selected Compose checkout.
 * Captures source bytes, engine ID, immutable container/network IDs and volume
 * creation identity; all private facts and callbacks are non-enumerable.
 * This does not publish a candidate, relabel resources, change an engine, open
 * the native generation store or authorize execution. A future transaction must
 * consume this binding explicitly and recheck it on the same engine under its
 * lease. Repeated checks cannot atomically freeze Docker or external editors.
 */
type BindingSelection = {
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
  readonly binary?: string;
  readonly requestedBranch?: string;
};
export async function acquireLegacyComposeAdoptionBinding(
  input: BindingSelection
): Promise<LegacyComposeAdoptionBinding> {
  return await acquireBinding(input, "image-only");
}

/** Distinct current-source/image proof; ordinary image-only admission is unchanged. */
export async function acquireLegacyComposeRetainedBasicBuildBinding(
  input: BindingSelection
): Promise<LegacyComposeAdoptionBinding> {
  return await acquireBinding(input, "basic-build");
}

/** Preparation self-selects a qualified owner; no caller-provided binding or bypass is accepted. */
export async function acquireLegacyComposeAdoptionPreparationBinding(
  input: BindingSelection
): Promise<LegacyComposeAdoptionBinding> {
  return await acquireBinding(input, "preparation");
}

export async function acquireLegacyComposeSourceBindBinding(
  input: BindingSelection
): Promise<LegacyComposeAdoptionBinding> {
  return await acquireBinding(input, "source-bind");
}

function requireInitialRetainedFamily(
  candidate: Readonly<Record<string, unknown>> | undefined,
  files: boolean
): boolean {
  if (files) {
    // Close the static family before any generated/env/material/engine acquisition.
    legacyComposeRetainedFileGrants(candidate);
  }
  const jobFamily =
    candidate !== undefined &&
    legacyComposeRetainedPlan(candidate).requiresV7 === true;
  if (jobFamily && !legacyComposeAdoptionCandidateSupported(candidate)) {
    refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
  }
  return jobFamily;
}

async function requireRetainedFileStaticLayout(opts: {
  readonly files: boolean;
  readonly generatedPresent: boolean;
  readonly root: string;
  readonly candidate: unknown;
  readonly signal?: AbortSignal;
}): Promise<void> {
  if (
    opts.files &&
    (opts.generatedPresent ||
      !(await legacyComposeAdoptionLayoutSupported({
        projectRoot: opts.root,
        candidate: opts.candidate,
        signal: opts.signal,
      })))
  ) {
    refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
  }
}

/** Explicit retained-file owner; preparation may select it only from closed authored intent. */
export async function acquireLegacyComposeRetainedFileBinding(
  input: BindingSelection
): Promise<LegacyComposeAdoptionBinding> {
  return await acquireBinding(input, "files");
}

async function acquireBinding(
  input: BindingSelection,
  purpose:
    | "image-only"
    | "basic-build"
    | "source-bind"
    | "preparation"
    | "files"
): Promise<LegacyComposeAdoptionBinding> {
  let signal: AbortSignal | undefined;
  try {
    const selected = selectLegacyComposeAdoption(input);
    const root = selected.root;
    signal = selected.signal;
    const timeoutMs = input.timeoutMs;
    const binary = input.binary;
    const route = JSON.stringify(routing());
    cancelled(signal);
    const source = await acquireLegacyAdoptionSourceInputs({
      projectRoot: root,
      signal,
      allowLinkedWorktree: true,
    });
    if (!source.ok) {
      refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
    }
    const branch = await acquireLegacyComposeBranch({
      root,
      configText: source.configText,
      composeText: source.composeText,
      requestedBranch: input.requestedBranch,
      signal,
    });
    const ordinary = planLegacyComposeAdoption({
      configText: source.configText,
      composeText: source.composeText,
      selectedComposeProject: branch?.proof.composeProject,
    });
    const filePlan =
      purpose === "files" ||
      (purpose === "preparation" && !ordinary.intent && !branch)
        ? planLegacyComposeRetainedFileAdoption(source)
        : undefined;
    const files = purpose === "files" || Boolean(filePlan?.intent);
    const routed =
      purpose === "preparation" && !ordinary.intent && !branch && !files
        ? planLegacyComposeRetainedRoutingAdoption(source)
        : undefined;
    const basicPlan =
      purpose === "basic-build" ||
      (purpose === "preparation" &&
        !ordinary.intent &&
        !routed?.intent &&
        !files)
        ? planLegacyComposeRetainedBasicBuildAdoption(source)
        : undefined;
    const basic =
      purpose === "basic-build" ||
      (purpose === "preparation" &&
        !ordinary.intent &&
        !routed?.intent &&
        !files &&
        !branch &&
        Boolean(basicPlan?.intent));
    const sources =
      purpose === "source-bind" ||
      (purpose === "preparation" &&
        !ordinary.intent &&
        !routed?.intent &&
        !basic &&
        !files &&
        !branch);
    if (
      branch &&
      (files || basic || sources || routed?.intent || !ordinary.intent)
    ) {
      refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
    }
    let planned = ordinary;
    if (files && filePlan) {
      planned = filePlan;
    } else if (routed?.intent) {
      planned = routed;
    } else if (sources) {
      planned = planLegacyComposeSourceBindAdoption(source);
    } else if (basic && basicPlan) {
      planned = basicPlan;
    }
    const intent = planned.intent;
    if (!intent) {
      // No binding family matched. Reuse the original refusal without
      // reading the checkout again or including any of the source text.
      if (
        purpose === "preparation" &&
        !branch &&
        ordinary.report.fields.some(
          (field) => field.code === UNROUTED_STORAGE_CODE
        )
      ) {
        throw new LegacyComposeAdoptionBindingError(
          "E_LEGACY_COMPOSE_BINDING_UNSUPPORTED",
          UNROUTED_STORAGE_CODE
        );
      }
      refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
    }
    const buildSource = basic
      ? await acquireLegacyComposeBuildSource({ source, signal })
      : undefined;
    const sourceBind = sources
      ? await acquireLegacyComposeSourceBind({ source, signal })
      : undefined;
    let mapper = mapLegacyNativeStorageAdoption;
    if (files) {
      mapper = mapLegacyNativeRetainedFileStorage;
    } else if (intent.routing) {
      mapper = mapLegacyNativeRetainedRouting;
    } else if (branch) {
      mapper = mapLegacyNativeBranchStorageAdoption;
    }
    const mapped = mapper({
      configText: source.configText,
      composeText: source.composeText,
    });
    const candidate =
      sourceBind?.candidate ?? buildSource?.candidate ?? mapped.candidate;
    const jobFamily = requireInitialRetainedFamily(candidate, files);
    if (
      branch &&
      (jobFamily ||
        buildSource ||
        planned.intent?.ownedNetwork ||
        planned.intent?.ownedNetworks)
    ) {
      refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
    }
    if (
      jobFamily &&
      (buildSource || !legacyComposeAdoptionCandidateSupported(candidate))
    ) {
      refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
    }
    let projection: LegacyComposeAdoptionProjection | undefined;
    let projected: Readonly<ProjectedPreparation> | undefined;
    const generatedPresent = await hasLegacyComposeGeneratedSources(
      root,
      signal,
      Boolean(branch)
    );
    await requireRetainedFileStaticLayout({
      files,
      generatedPresent,
      root,
      candidate,
      signal,
    });
    if (
      candidate &&
      (intent.routing !== undefined ||
        generatedPresent ||
        !(await legacyComposeAdoptionLayoutSupported({
          projectRoot: root,
          candidate,
          signal,
        })))
    ) {
      if (files || sourceBind || buildSource || jobFamily || branch) {
        refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
      }
      projection = await LegacyComposeAdoptionProjection.acquire({
        source,
        signal,
        binary,
        retainedRouting: intent.routing !== undefined,
      });
      const resolved = await projection.resolve({ signal });
      const prepared = {
        candidate: resolved.candidate,
        composeFiles: resolved.composeFiles,
        composeEnv: resolved.composeEnv,
        metadata: resolved.metadata,
        projectionProof: resolved.projectionProof,
        localFields: resolved.localFields,
      };
      // Private interpolation values for the runtime config-hash probe only.
      Object.defineProperty(prepared, "composeEnv", { enumerable: false });
      projected = Object.freeze(prepared);
    }
    const layoutSupported = async (selectedSignal?: AbortSignal) => {
      if (branch) {
        await acquireLegacyComposeBranch({
          root,
          configText: source.configText,
          composeText: source.composeText,
          requestedBranch: input.requestedBranch,
          saved: branch.proof,
          signal: selectedSignal,
        });
      }
      if (projection) {
        await projection.assertFresh({ signal: selectedSignal });
        return;
      }
      if (buildSource) {
        await buildSource.assertFresh({ signal: selectedSignal });
      }
      if (
        await hasLegacyComposeGeneratedSources(
          root,
          selectedSignal,
          Boolean(branch)
        )
      ) {
        refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
      }
      if (
        !(
          candidate &&
          (await legacyComposeAdoptionLayoutSupported({
            projectRoot: root,
            candidate,
            signal: selectedSignal,
          }))
        )
      ) {
        refuse("E_LEGACY_COMPOSE_BINDING_UNSUPPORTED");
      }
    };
    await layoutSupported(signal);
    const initialFileSources = files
      ? await observeLegacyComposeRetainedFileSources({
          projectRoot: root,
          candidate,
          signal,
        })
      : undefined;
    const inspectBinding = (selectedSignal = signal) => {
      if (files) {
        return inspectLegacyComposeRetainedFileResources({
          root,
          intent,
          candidate,
          signal: selectedSignal,
          timeoutMs,
        });
      }
      if (sources && "sourceBinds" in intent) {
        return inspectLegacyComposeSourceBindResources({
          root,
          intent,
          signal: selectedSignal,
          timeoutMs,
        });
      }
      return inspectLegacyComposeAdoptionResources({
        root,
        intent,
        signal: selectedSignal,
        timeoutMs,
        composeFiles: projected?.composeFiles,
        ...(branch
          ? {
              composeFiles: branch.composeFiles,
              selectedBranch: branch.proof.branch,
            }
          : {}),
      });
    };
    const baseline = sourceBind
      ? await sourceBind.withFresh({ signal }, inspectBinding)
      : await inspectBinding();
    const fileProof = files
      ? await observeLegacyComposeRetainedFileProof({
          projectRoot: root,
          candidate,
          containers: await inspectLegacyComposeContainerStates({
            binding: baseline,
            signal,
            timeoutMs,
          }).then((states) =>
            baseline.containers.map((container) => ({
              ...container,
              running:
                states.find((state) => state.id === container.id)?.running ===
                true,
            }))
          ),
          signal,
          probe: createNativeComposeProbe({ signal, timeoutMs }),
        })
      : undefined;
    if (
      fileProof &&
      JSON.stringify(fileProof.sources) !== JSON.stringify(initialFileSources)
    ) {
      refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
    }
    const buildImages = buildSource
      ? await inspectLegacyComposeRetainedBuildImages({
          binding: baseline,
          composeFile: baseline.composeFile,
          signal,
          timeoutMs,
        })
      : undefined;
    freezeImportValue(baseline);
    // A routed binding's engine facts are read once here and again by every
    // `assertFresh`. The rechecks with nothing but read-only work since the
    // read before them keep the source, layout and projection checks only
    // (HACK-2986).
    const routedBaseline = baseline.binding_version === 14;
    const assertFresh = async (
      current: {
        readonly projectRoot: string;
        readonly signal?: AbortSignal;
      },
      depth: "engine" | "sources" = "engine"
    ) => {
      let currentSignal = signal;
      try {
        const selectedCurrent = selectLegacyComposeAdoption(current);
        const currentRoot = selectedCurrent.root;
        const suppliedSignal = selectedCurrent.signal;
        currentSignal =
          signal && suppliedSignal
            ? AbortSignal.any([signal, suppliedSignal])
            : (suppliedSignal ?? signal);
        cancelled(signal);
        cancelled(currentSignal);
        if (currentRoot !== root || JSON.stringify(routing()) !== route) {
          refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
        }
        await source.assertFresh({ signal: currentSignal });
        await layoutSupported(currentSignal);
        if (depth === "sources") {
          cancelled(signal);
          return;
        }
        const inspectCurrent = () => inspectBinding(currentSignal);
        const observed = sourceBind
          ? await sourceBind.withFresh(
              { signal: currentSignal },
              inspectCurrent
            )
          : await inspectCurrent();
        if (JSON.stringify(observed) !== JSON.stringify(baseline)) {
          refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
        }
        if (fileProof) {
          await observeLegacyComposeRetainedFileProof({
            projectRoot: root,
            candidate,
            containers: await inspectLegacyComposeContainerStates({
              binding: observed,
              signal: currentSignal,
              timeoutMs,
            }).then((states) =>
              observed.containers.map((container) => ({
                ...container,
                running:
                  states.find((state) => state.id === container.id)?.running ===
                  true,
              }))
            ),
            saved: fileProof,
            signal: currentSignal,
            probe: createNativeComposeProbe({
              signal: currentSignal,
              timeoutMs,
            }),
          });
          if (
            JSON.stringify(
              await inspectResources({
                root,
                intent,
                signal: currentSignal,
                timeoutMs,
                fileCandidate: candidate,
              })
            ) !== JSON.stringify(baseline)
          ) {
            refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
          }
        }
        if (
          buildImages &&
          JSON.stringify(
            await inspectLegacyComposeRetainedBuildImages({
              binding: observed,
              composeFile: observed.composeFile,
              signal: currentSignal,
              timeoutMs,
            })
          ) !== JSON.stringify(buildImages)
        ) {
          refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
        }
        await source.assertFresh({ signal: currentSignal });
        await layoutSupported(currentSignal);
        cancelled(signal);
        if (JSON.stringify(routing()) !== route) {
          refuse("E_LEGACY_COMPOSE_BINDING_CHANGED");
        }
      } catch (error: unknown) {
        translate(error, currentSignal);
      }
    };
    const result: LegacyComposeAdoptionBinding = {
      report: {
        binding_version: baseline.binding_version,
        status: "verified",
        adoption: "not_performed",
        containers: baseline.containers.length,
        volumes: baseline.volumes.length,
      },
      assertFresh: (current) => assertFresh(current),
      assertSourceFresh: (current) => assertFresh(current, "sources"),
      resolveBinding: async (current) => {
        await assertFresh(current);
        return baseline;
      },
      resolvePreparationInputs: async (current) => {
        await assertFresh(current, routedBaseline ? "sources" : "engine");
        const result = {
          configText: source.configText,
          composeText: source.composeText,
          binding: baseline,
          sourceFiles: source.sourceFiles,
          ...(branch ? { branch: branch.proof } : {}),
          ...(fileProof ? { fileProof } : {}),
          ...(projected ? { projection: projected } : {}),
          ...(sourceBind ? { sourceBindProof: sourceBind.proof } : {}),
          ...(buildSource && buildImages
            ? {
                build: Object.freeze({
                  source: buildSource.proof,
                  images: buildImages,
                }),
              }
            : {}),
        };
        for (const key of [
          "configText",
          "composeText",
          "binding",
          "sourceFiles",
          "branch",
          "projection",
          "sourceBindProof",
          "fileProof",
          "build",
        ]) {
          Object.defineProperty(result, key, { enumerable: false });
        }
        return Object.freeze(result);
      },
    };
    freezeImportValue(result.report);
    for (const key of [
      "assertFresh",
      "assertSourceFresh",
      "resolveBinding",
      "resolvePreparationInputs",
    ]) {
      Object.defineProperty(result, key, { enumerable: false });
    }
    await assertFresh(
      { projectRoot: root, signal },
      routedBaseline ? "sources" : "engine"
    );
    return Object.freeze(result);
  } catch (error: unknown) {
    translate(error, signal);
  }
}

import { isRecord } from "./guards.ts";
import { literalComposeArg } from "./native-config-import-argv.ts";
import {
  legacyComposeMountTargetsOverlap,
  mapLegacyComposeSourceBind,
} from "./native-config-import-bind.ts";
import { mapLegacyComposeBuild } from "./native-config-import-build.ts";
import {
  mapLegacyComposeFileDeclaration,
  mapLegacyComposeFileGrant,
  type RetainedFilePermissionPolicy,
} from "./native-config-import-files.ts";
import {
  legacyComposeJobNames,
  legacyComposeOneShotMarker,
} from "./native-config-import-jobs.ts";
import { mapLegacyOwnedNetwork } from "./native-config-import-network.ts";
import {
  type ImportDocument,
  type ImportField,
  importPointer,
  parseImportDocument,
} from "./native-config-import-parser.ts";
import {
  legacyComposeCompletedJobTargets,
  legacyComposeMixedJobDependency,
  mapLegacyComposeDependencies,
  mapLegacyComposeHealthcheck,
} from "./native-config-import-readiness.ts";
import {
  legacyRoutingStorageDocument,
  mapLegacyComposeRouting,
  previewCheckoutRouting,
} from "./native-config-import-routing.ts";
import { mapLegacySettings } from "./native-config-import-settings.ts";
import {
  mapLegacyComposeSourceBindStorage,
  mapLegacyComposeStorage,
} from "./native-config-import-storage.ts";
import { normalizeEnvConfigName } from "./project.ts";
import { parseRuntimeEngine } from "./runtime-engine.ts";

const NAME = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
const RESTART = /^on-failure(?::([1-9]\d*))?$/;
const OVERLAY_INPUT = /^[A-Za-z0-9]+(?:[-_ ][A-Za-z0-9]+)*$/;
export const UNROUTED_STORAGE_CODE =
  "dev_host_with_storage_requires_retained_route";
export const UNROUTED_STORAGE_ADVICE =
  "To keep dev_host and named volumes together, Hack needs a matching Compose route it can retain. Keep your existing files and volumes.";

export type NativeImportReport = {
  readonly report_version: 1;
  readonly complete: boolean;
  readonly adoption: "not_performed";
  readonly fields: readonly ImportField[];
};
export type NativeImportPlan = {
  readonly report: NativeImportReport;
  /** Private authored static candidate, never a CLI report or a partially converted input. */
  readonly candidate?: Readonly<Record<string, unknown>>;
};
const retainedFilePolicies = new WeakMap<
  Readonly<Record<string, unknown>>,
  readonly RetainedFilePermissionPolicy[]
>();

/** Private raw grant intent issued only by the strict retained-purpose source mapper. No runtime authority. */
export function legacyNativeRetainedFilePolicies(
  candidate: unknown
): readonly RetainedFilePermissionPolicy[] | undefined {
  return isRecord(candidate) ? retainedFilePolicies.get(candidate) : undefined;
}

export function freezeImportValue(value: unknown): void {
  if (isRecord(value) || Array.isArray(value)) {
    for (const entry of Object.values(value)) {
      freezeImportValue(entry);
    }
    Object.freeze(value);
  }
}

/** JSON-safe wrapper; authored values require explicit private access. */
export function nativeImportResult(opts: {
  readonly fields: readonly ImportField[];
  readonly candidate?: Record<string, unknown>;
}): NativeImportPlan {
  const complete =
    opts.candidate !== undefined &&
    !opts.fields.some((item) => item.status === "refused");
  const result: NativeImportPlan = {
    report: {
      report_version: 1,
      complete,
      adoption: "not_performed",
      fields: [...opts.fields].sort(
        (a, b) =>
          a.document.localeCompare(b.document) ||
          a.pointer.localeCompare(b.pointer)
      ),
    },
  };
  if (complete) {
    freezeImportValue(opts.candidate);
    Object.defineProperty(result, "candidate", { value: opts.candidate });
  }
  freezeImportValue(result.report);
  return Object.freeze(result);
}

type MappingContext = {
  readonly config: Record<string, unknown>;
  readonly candidate: Record<string, unknown>;
  readonly mark: (
    document: ImportDocument,
    pointer: string,
    target: string,
    code?: string,
    descendants?: boolean
  ) => void;
  readonly refuse: (
    document: ImportDocument,
    pointer: string,
    code: string,
    descendants?: boolean
  ) => void;
};

function mappingFields(
  fields: ImportField[]
): Pick<MappingContext, "mark" | "refuse"> {
  return {
    mark(document, pointer, target, code = "exact", descendants = false) {
      for (const [index, item] of fields.entries()) {
        if (
          item.document === document &&
          (item.pointer === pointer ||
            (descendants && item.pointer.startsWith(`${pointer}/`)))
        ) {
          fields[index] = {
            ...item,
            status: code === "exact" ? "exact" : "normalized",
            code,
            target,
          };
        }
      }
    },
    refuse(document, pointer, code, descendants = false) {
      let found = false;
      for (const [index, item] of fields.entries()) {
        if (
          item.document === document &&
          (item.pointer === pointer ||
            (descendants && item.pointer.startsWith(`${pointer}/`)))
        ) {
          fields[index] = { ...item, status: "refused", code };
          found = true;
        }
      }
      if (!found) {
        fields.push({
          document,
          pointer,
          line: 1,
          column: 1,
          status: "refused",
          code,
        });
      }
    },
  };
}

type NativeImportPurpose =
  | "preview"
  | "adoption-baseline"
  | "completed-job-adoption"
  | "retained-basic-build"
  | "retained-routing"
  | "retained-source-bind"
  | "storage-adoption"
  | "branch-storage-adoption"
  | "retained-file-baseline"
  | "retained-file-storage";

/**
 * Closed, pure conversion. Every raw field starts refused until explicitly mapped.
 * Completeness here describes mapping coverage; the preview owner separately requires
 * authoritative compiler validation before exposing a complete public preview.
 */

function mapLegacyNativeInput(opts: {
  readonly configText: string;
  readonly composeText: string;
  readonly purpose: NativeImportPurpose;
}): NativeImportPlan {
  const config = parseImportDocument({
    text: opts.configText,
    document: "config",
  });
  const compose = parseImportDocument({
    text: opts.composeText,
    document: "compose",
  });
  const fields = [...config.fields, ...compose.fields];
  if (!(config.value && compose.value)) {
    return nativeImportResult({ fields });
  }
  const { mark, refuse } = mappingFields(fields);
  const candidate: Record<string, unknown> = { schema_version: 1 };
  const name = config.value.name;
  if (typeof name === "string" && NAME.test(name)) {
    candidate.name = name;
    mark("config", "/name", "/name");
  } else {
    refuse("config", "/name", "explicit_canonical_name_required");
  }
  if (
    Object.hasOwn(config.value, "$schema") &&
    typeof config.value.$schema === "string"
  ) {
    mark("config", "/$schema", "", "editor_metadata");
  }
  const runtime = config.value.runtime;
  const engine = isRecord(runtime)
    ? parseRuntimeEngine(runtime.engine)
    : undefined;
  if (engine) {
    candidate.runtime = { engine };
    mark("config", "/runtime", "/runtime");
    mark("config", "/runtime/engine", "/runtime/engine");
  }
  if (Object.hasOwn(compose.value, "name")) {
    if (compose.value.name === name && typeof name === "string") {
      mark("compose", "/name", "/name");
    } else {
      refuse("compose", "/name", "runtime_identity_conflict");
    }
  }
  const context = { config: config.value, candidate, mark, refuse };
  const routing =
    opts.purpose === "retained-routing"
      ? mapLegacyComposeRouting({
          config: config.value,
          compose: compose.value,
        })
      : undefined;
  if (opts.purpose === "retained-routing" && !routing) {
    refuse("config", "/dev_host", "explicit_retained_routing_required");
  }
  mapOverlay(context);
  mapWorktree(context);
  // Convert preview only: adoption purposes keep their existing contracts
  // (including routing's and branch storage's own dev_host/oauth handling)
  // until the convert apply path is widened.
  if (opts.purpose === "preview") {
    mapLegacySettings({ config: config.value, candidate, mark, refuse });
  }
  if (opts.purpose === "branch-storage-adoption") {
    if (
      typeof config.value.dev_host === "string" &&
      config.value.dev_host.length > 0
    ) {
      mark("config", "/dev_host", "", "retained_branch_host_metadata");
    } else {
      refuse("config", "/dev_host", "branch_host_required");
    }
  }
  mapServices({
    source: compose.value.services,
    candidate,
    mark,
    refuse,
    buildPreview:
      opts.purpose === "preview" || opts.purpose === "retained-basic-build",
    jobPreview:
      opts.purpose !== "adoption-baseline" &&
      opts.purpose !== "retained-source-bind" &&
      opts.purpose !== "retained-basic-build" &&
      opts.purpose !== "retained-routing" &&
      opts.purpose !== "retained-file-baseline" &&
      opts.purpose !== "retained-file-storage",
  });
  if (routing) {
    Object.assign(candidate, routing.candidate);
    for (const pointer of routing.pointers) {
      mark(
        pointer.document,
        pointer.source,
        pointer.target,
        "existing_routing_binding",
        true
      );
    }
  } else if (
    opts.purpose !== "preview" ||
    !mapCheckoutRoute(context, compose.value)
  ) {
    mapOwnedNetwork({
      project: name,
      compose: compose.value,
      candidate,
      mark,
      refuse,
      purpose: opts.purpose,
    });
  }
  if (opts.purpose === "preview") {
    mapFileCandidate({
      compose: compose.value,
      candidate,
      mark,
      refuse,
      retainedPermissions: false,
      policies: [],
    });
    mapSourceBindCandidate({
      ...context,
      compose: compose.value,
      retainedExisting: false,
    });
  }
  if (opts.purpose === "retained-source-bind") {
    mapSourceBindCandidate({
      ...context,
      compose: compose.value,
      retainedExisting: true,
    });
  }
  if (
    opts.purpose === "storage-adoption" ||
    opts.purpose === "branch-storage-adoption" ||
    opts.purpose === "retained-basic-build" ||
    opts.purpose === "retained-routing" ||
    opts.purpose === "retained-file-storage"
  ) {
    mapStorageCandidate({
      config: config.value,
      compose: routing
        ? legacyRoutingStorageDocument(compose.value)
        : compose.value,
      candidate,
      mark,
      refuse,
    });
  }
  if (
    opts.purpose === "retained-file-baseline" ||
    opts.purpose === "retained-file-storage"
  ) {
    const policies: RetainedFilePermissionPolicy[] = [];
    mapFileCandidate({
      compose: compose.value,
      candidate,
      mark,
      refuse,
      retainedPermissions: true,
      policies,
    });
    policies.sort(
      (a, b) =>
        a.service.localeCompare(b.service) || a.target.localeCompare(b.target)
    );
    freezeImportValue(policies);
    retainedFilePolicies.set(candidate, policies);
  }
  if (
    opts.purpose === "preview" ||
    opts.purpose === "adoption-baseline" ||
    opts.purpose === "completed-job-adoption"
  ) {
    explainUnroutedStorage({
      config: config.value,
      compose: compose.value,
      fields,
      preview: opts.purpose === "preview",
    });
  }
  return nativeImportResult({ fields, candidate });
}

/**
 * File import maps the host but cannot take the volumes. Ordinary adoption
 * can retain the volumes but needs a route to keep the host. Refine only an
 * existing refusal, without changing either mapper's admission decision.
 */
function explainUnroutedStorage(opts: {
  readonly config: Record<string, unknown>;
  readonly compose: Record<string, unknown>;
  readonly fields: ImportField[];
  readonly preview: boolean;
}) {
  const { config, compose, fields, preview } = opts;
  if (
    typeof config.dev_host !== "string" ||
    !config.dev_host ||
    Object.hasOwn(config, "worktree") ||
    !Object.hasOwn(compose, "volumes")
  ) {
    return;
  }
  const index = fields.findIndex(
    (field) =>
      field.document === (preview ? "compose" : "config") &&
      field.pointer === (preview ? "/volumes" : "/dev_host") &&
      field.status === "refused" &&
      field.code === "unsupported_field"
  );
  const field = fields[index];
  if (
    field &&
    mapLegacyComposeStorage({ config, compose })?.intent.volumes.length &&
    !mapLegacyComposeRouting({ config, compose })
  ) {
    fields[index] = { ...field, code: UNROUTED_STORAGE_CODE };
  }
}

/** Map declarations only. The original containers, networks and files are untouched. */
function mapCheckoutRoute(
  ctx: MappingContext,
  compose: Record<string, unknown>
): boolean {
  const checkout = previewCheckoutRouting({ config: ctx.config, compose });
  if (!(checkout && isRecord(ctx.candidate.services))) {
    return false;
  }
  const service = ctx.candidate.services[checkout.name];
  if (!isRecord(service) || Object.hasOwn(service, "mounts")) {
    return false;
  }
  const base = `/services/${checkout.name}`;
  // The literal .. source is the parent of the .hack directory containing
  // both inputs. It cannot be a missing child that Compose would create.
  service.mounts = [{ source: ".", target: "/app", access: "read-write" }];
  ctx.mark(
    "compose",
    `${base}/volumes`,
    `${base}/mounts`,
    "compose_checkout_bind",
    true
  );
  Object.assign(ctx.candidate, checkout.candidate);
  if (checkout.httpProbe) {
    ctx.refuse(
      "compose",
      `${base}/healthcheck`,
      "http_probe_contract_unsupported",
      true
    );
  }
  // The Compose renderer derives hack-dev and the default attachment from
  // the route. A private bridge is a separate policy the route cannot carry.
  for (const pointer of checkout.pointers) {
    const network = pointer.target.startsWith("/existing_ingress");
    if (network && checkout.isolated) {
      ctx.refuse(
        pointer.document,
        pointer.source,
        "isolated_ingress_unsupported",
        true
      );
      continue;
    }
    ctx.mark(
      pointer.document,
      pointer.source,
      network ? `/routes/http/${checkout.name}` : pointer.target,
      network ? "compose_route_ingress" : "compose_checkout_route",
      true
    );
  }
  return true;
}

function mapOwnedNetwork(
  opts: Pick<MappingContext, "candidate" | "mark" | "refuse"> & {
    readonly project: unknown;
    readonly compose: Record<string, unknown>;
    readonly purpose: NativeImportPurpose;
  }
): void {
  if (typeof opts.project !== "string") {
    return;
  }
  const mapping = mapLegacyOwnedNetwork({
    project: opts.project,
    compose: opts.compose,
  });
  if (mapping.kind === "omitted") {
    return;
  }
  if (mapping.kind === "refused") {
    opts.refuse("compose", mapping.pointer, mapping.code);
    return;
  }
  if (
    opts.purpose === "retained-file-baseline" ||
    opts.purpose === "retained-file-storage"
  ) {
    opts.refuse("compose", "/networks", "retained_file_network_unsupported");
    return;
  }
  if (
    opts.purpose === "retained-basic-build" ||
    opts.purpose === "retained-source-bind"
  ) {
    opts.refuse(
      "compose",
      "/networks",
      "retained_build_network_adoption_unqualified"
    );
    return;
  }
  if (
    opts.purpose !== "preview" &&
    isRecord(opts.candidate.jobs) &&
    Object.keys(opts.candidate.jobs).length > 0
  ) {
    opts.refuse("compose", "/networks", "owned_bridge_jobs_unsupported");
    return;
  }
  if (mapping.kind === "owned") {
    const { logical, internal, attachments } = mapping.intent;
    opts.candidate.networks = { [logical]: { internal } };
    for (const { service, aliases } of attachments) {
      const workload = candidateWorkload(opts.candidate, service);
      if (isRecord(workload)) {
        workload.networks = { [logical]: { aliases: [...aliases] } };
      }
    }
  } else {
    opts.candidate.networks = Object.fromEntries(
      mapping.intent.networks.map(({ logical, internal }) => [
        logical,
        { internal },
      ])
    );
    for (const { service, networks } of mapping.intent.attachments) {
      const workload = candidateWorkload(opts.candidate, service);
      if (isRecord(workload)) {
        workload.networks = Object.fromEntries(
          networks.map(({ logical, aliases }) => [
            logical,
            { aliases: [...aliases] },
          ])
        );
      }
    }
  }
  for (const { source, target, code } of mapping.pointers) {
    opts.mark(
      "compose",
      source,
      workloadTarget(opts.candidate, target),
      code,
      true
    );
  }
}

function candidateWorkload(candidate: Record<string, unknown>, name: string) {
  for (const key of ["services", "jobs"]) {
    const namespace = Object.hasOwn(candidate, key)
      ? candidate[key]
      : undefined;
    if (isRecord(namespace) && Object.hasOwn(namespace, name)) {
      return namespace[name];
    }
  }
  return undefined;
}

/** Rebase only native workload pointers; original Compose source locations remain intact. */
function workloadTarget(
  candidate: Record<string, unknown>,
  target: string
): string {
  const prefix = "/services/";
  if (!target.startsWith(prefix)) {
    return target;
  }
  const name = target.slice(prefix.length).split("/")[0];
  return name &&
    Object.hasOwn(candidate, "jobs") &&
    isRecord(candidate.jobs) &&
    Object.hasOwn(candidate.jobs, name)
    ? target.replace(prefix, "/jobs/")
    : target;
}

/** Read-only preview keeps named storage refused until a separate verified adoption owner binds it. */
export function mapLegacyNativeImport(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "preview",
  });
}

/** Retained resource planning must not inherit preview-only build, file or job authority. */
export function mapLegacyNativeAdoptionBaseline(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({ ...opts, purpose: "adoption-baseline" });
}

/** Pure v7 baseline used only after the retained owner has selected its closed static job family. */
export function mapLegacyNativeCompletedJobAdoptionBaseline(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({ ...opts, purpose: "completed-job-adoption" });
}

/** Private static candidate with the same closed mappings plus strictly qualified local named storage. No ownership grant. */
export function mapLegacyNativeStorageAdoption(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "storage-adoption",
  });
}

/** Branch-selected original resources; only the authored host marker differs from the base candidate. */
export function mapLegacyNativeBranchStorageAdoption(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "branch-storage-adoption",
  });
}

/**
 * Private closed build-and-storage intent for the retained original-image owner.
 * This does not grant adoption or build authority. The image-only baseline and
 * ordinary storage mapper deliberately retain their previous refusals.
 */
export function mapLegacyNativeRetainedBasicBuild(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "retained-basic-build",
  });
}

/** Literal legacy origins only. A complete map grants no ingress or retained resource authority. */
export function mapLegacyNativeRetainedRouting(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "retained-routing",
  });
}

/** Private directory-plus-named-storage map; no path creation or ownership grant. */
export function mapLegacyNativeRetainedSourceBind(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "retained-source-bind",
  });
}

function mapSourceBindCandidate(
  opts: MappingContext & {
    readonly compose: Record<string, unknown>;
    readonly retainedExisting: boolean;
  }
): void {
  const storage = opts.retainedExisting
    ? mapLegacyComposeSourceBindStorage({
        config: opts.config,
        compose: opts.compose,
      })
    : undefined;
  if (opts.retainedExisting && !storage) {
    opts.refuse(
      "compose",
      "/services",
      "existing_source_bind_mapping_required"
    );
    return;
  }
  if (storage?.intent.volumes.length) {
    opts.candidate.storage = Object.fromEntries(
      storage.intent.volumes.map((volume) => [
        volume.storage,
        { kind: "persistent", scope: "worktree" },
      ])
    );
    for (const [pointer, target] of storage.accepted) {
      if (target.startsWith("/existing_storage")) {
        opts.mark(
          "compose",
          pointer,
          target.replace("/existing_storage", "/storage"),
          "exact",
          true
        );
      }
    }
  }
  if (!isRecord(opts.compose.services)) {
    return;
  }
  for (const [name, declaration] of Object.entries(opts.compose.services)) {
    const service = candidateWorkload(opts.candidate, name);
    if (
      opts.retainedExisting &&
      isRecord(declaration) &&
      Object.hasOwn(declaration, "pull_policy") &&
      declaration.pull_policy !== "never"
    ) {
      opts.refuse(
        "compose",
        importPointer(importPointer("/services", name), "pull_policy"),
        "retained_bind_image_acquisition_unsupported"
      );
    }
    if (
      !(
        isRecord(declaration) &&
        isRecord(service) &&
        Array.isArray(declaration.volumes) &&
        declaration.volumes.length
      )
    ) {
      continue;
    }
    // The first source-bind preview does not silently overwrite file-grant mounts.
    if (Object.hasOwn(service, "mounts")) {
      continue;
    }
    const targets: string[] = [];
    const mapped = declaration.volumes.map((raw) => {
      const bind = mapLegacyComposeSourceBind(raw, {
        retainedExisting: opts.retainedExisting,
      });
      if (bind) {
        return {
          source: bind.source,
          target: bind.target,
          access: bind.readOnly ? "read-only" : "read-write",
        };
      }
      let target: unknown;
      if (typeof raw === "string") {
        target = raw.split(":")[1];
      } else if (isRecord(raw)) {
        target = raw.target;
      }
      const named = storage?.intent.mounts.find(
        (entry) => entry.service === name && entry.target === target
      );
      return named
        ? {
            storage: named.storage,
            target: named.target,
            access: named.readOnly ? "read-only" : "read-write",
          }
        : undefined;
    });
    let valid = true;
    for (const entry of mapped) {
      if (
        !entry ||
        targets.some((target) =>
          legacyComposeMountTargetsOverlap(target, entry.target)
        )
      ) {
        valid = false;
        break;
      }
      targets.push(entry.target);
    }
    if (!valid) {
      continue;
    }
    service.mounts = mapped;
    const pointer = importPointer(importPointer("/services", name), "volumes");
    const target = workloadTarget(opts.candidate, `/services/${name}/mounts`);
    opts.mark("compose", pointer, target, "compose_bind_source_rebased", true);
    declaration.volumes.forEach((raw, index) => {
      const bind = mapLegacyComposeSourceBind(raw, {
        retainedExisting: opts.retainedExisting,
      });
      if (bind && isRecord(raw)) {
        opts.mark(
          "compose",
          `${pointer}/${index}/source`,
          `${target}/${index}/source`,
          "compose_bind_source_rebased"
        );
        opts.mark(
          "compose",
          `${pointer}/${index}/target`,
          `${target}/${index}/target`
        );
        opts.mark(
          "compose",
          `${pointer}/${index}/read_only`,
          `${target}/${index}/access`
        );
        opts.mark(
          "compose",
          `${pointer}/${index}/bind`,
          `${target}/${index}`,
          "no_host_path_creation",
          true
        );
        opts.mark(
          "compose",
          `${pointer}/${index}/type`,
          `${target}/${index}`,
          "source_bind"
        );
      }
    });
  }
}

/** Explicit file-owner source baseline. Mapping alone never binds material or authorizes retained effects. */
export function mapLegacyNativeRetainedFileAdoptionBaseline(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "retained-file-baseline",
  });
}

/** Original local storage is mapped first; explicit file grants append rather than erase its mounts. */
export function mapLegacyNativeRetainedFileStorage(opts: {
  readonly configText: string;
  readonly composeText: string;
}): NativeImportPlan {
  return mapLegacyNativeInput({
    configText: opts.configText,
    composeText: opts.composeText,
    purpose: "retained-file-storage",
  });
}

type FileMappingContext = Pick<
  MappingContext,
  "candidate" | "mark" | "refuse"
> & {
  readonly retainedPermissions: boolean;
  readonly policies: RetainedFilePermissionPolicy[];
};

function mapFileDeclarations(
  opts: FileMappingContext & {
    readonly namespace: string;
    readonly source: unknown;
  }
): void {
  const { namespace, source } = opts;
  if (!isRecord(source)) {
    opts.refuse("compose", `/${namespace}`, "invalid_file_declarations");
    return;
  }
  const definitions: Record<string, unknown> = Object.create(null);
  opts.mark("compose", `/${namespace}`, `/${namespace}`);
  for (const [name, raw] of Object.entries(source)) {
    const pointer = importPointer(`/${namespace}`, name);
    const declaration = mapLegacyComposeFileDeclaration(raw);
    if (!NAME.test(name) || name.length > 63 || !declaration) {
      opts.refuse(
        "compose",
        pointer,
        "invalid_or_unsupported_file_declaration"
      );
      continue;
    }
    definitions[name] = declaration;
    opts.mark("compose", pointer, pointer);
    opts.mark(
      "compose",
      importPointer(pointer, "file"),
      importPointer(pointer, "file"),
      "compose_file_source_rebased"
    );
  }
  Object.defineProperty(opts.candidate, namespace, {
    value: definitions,
    enumerable: true,
    configurable: true,
    writable: true,
  });
}

function mapFileGrantEntries(
  opts: FileMappingContext & {
    readonly kind: "config" | "secret";
    readonly grants: unknown;
    readonly pointer: string;
    readonly targetPointer: string;
    readonly mounts: unknown[];
    readonly serviceName: string;
  }
): void {
  if (!Array.isArray(opts.grants)) {
    opts.refuse("compose", opts.pointer, "invalid_file_grants");
    return;
  }
  opts.mark(
    "compose",
    opts.pointer,
    `${opts.targetPointer}/mounts`,
    "compose_explicit_file_grants"
  );
  for (const [index, raw] of opts.grants.entries()) {
    const entryPointer = importPointer(opts.pointer, index);
    const mapped = mapLegacyComposeFileGrant({
      kind: opts.kind,
      value: raw,
      retainedPermissions: opts.retainedPermissions,
    });
    if (!mapped) {
      opts.refuse("compose", entryPointer, "invalid_or_unsupported_file_grant");
      continue;
    }
    const target = `${opts.targetPointer}/mounts/${opts.mounts.length}`;
    opts.mounts.push(mapped.grant);
    if (opts.retainedPermissions && mapped.declaredMode !== undefined) {
      opts.policies.push({
        service: opts.serviceName,
        kind: opts.kind,
        name:
          "config" in mapped.grant ? mapped.grant.config : mapped.grant.secret,
        target: mapped.grant.target,
        declaredMode: mapped.declaredMode,
      });
    }
    for (const field of mapped.fields) {
      opts.mark(
        "compose",
        field.source === ""
          ? entryPointer
          : importPointer(entryPointer, field.source),
        field.target === "" ? target : importPointer(target, field.target),
        field.code
      );
    }
  }
}

function mapServiceFileGrants(
  opts: FileMappingContext & {
    readonly name: string;
    readonly source: Record<string, unknown>;
    readonly service: Record<string, unknown>;
  }
): void {
  const hasExistingMounts = Object.hasOwn(opts.service, "mounts");
  const existingMounts = hasExistingMounts ? opts.service.mounts : undefined;
  const servicePointer = importPointer("/services", opts.name);
  const targetPointer = workloadTarget(opts.candidate, servicePointer);
  if (hasExistingMounts && !Array.isArray(existingMounts)) {
    opts.refuse("compose", servicePointer, "invalid_existing_mount_projection");
    return;
  }
  const mounts: unknown[] = Array.isArray(existingMounts)
    ? [...existingMounts]
    : [];
  for (const kind of ["config", "secret"] as const) {
    const namespace = `${kind}s`;
    if (Object.hasOwn(opts.source, namespace)) {
      mapFileGrantEntries({
        ...opts,
        kind,
        grants: opts.source[namespace],
        pointer: importPointer(servicePointer, namespace),
        targetPointer,
        mounts,
        serviceName: opts.name,
      });
    }
  }
  if (mounts.length > 0) {
    Object.defineProperty(opts.service, "mounts", {
      value: mounts,
      enumerable: true,
      configurable: true,
      writable: true,
    });
  }
}

function mapFileCandidate(
  opts: FileMappingContext & { readonly compose: Record<string, unknown> }
): void {
  for (const namespace of ["configs", "secrets"]) {
    if (Object.hasOwn(opts.compose, namespace)) {
      mapFileDeclarations({
        ...opts,
        namespace,
        source: opts.compose[namespace],
      });
    }
  }
  const sources = opts.compose.services;
  if (!isRecord(sources)) {
    return;
  }
  for (const [name, source] of Object.entries(sources)) {
    const service = candidateWorkload(opts.candidate, name);
    if (isRecord(source) && isRecord(service)) {
      mapServiceFileGrants({ ...opts, name, source, service });
    }
  }
}

function mapStorageCandidate(
  opts: MappingContext & { readonly compose: Record<string, unknown> }
) {
  const storage = mapLegacyComposeStorage({
    config: opts.config,
    compose: opts.compose,
  });
  if (!storage) {
    opts.refuse(
      "compose",
      "/volumes",
      "explicit_identity_and_owned_storage_required"
    );
    return;
  }
  opts.candidate.storage = Object.fromEntries(
    storage.intent.volumes.map((volume) => [
      volume.storage,
      { kind: "persistent", scope: "worktree" },
    ])
  );
  for (const [pointer, target] of storage.accepted) {
    const mapped =
      target
        .replace("/existing_storage", "/storage")
        .replace("/existing_mounts/", "/services/") +
      (target.startsWith("/existing_mounts/") ? "/mounts" : "");
    opts.mark(
      "compose",
      pointer,
      workloadTarget(opts.candidate, mapped),
      "exact",
      true
    );
  }
  for (const name of storage.intent.services) {
    const service = candidateWorkload(opts.candidate, name);
    if (!isRecord(service)) {
      continue;
    }
    const mounts = storage.mounts.filter((mount) => mount.service === name);
    if (mounts.length) {
      service.mounts = mounts.map((mount) => ({
        storage: mount.storage,
        target: mount.target,
        access: mount.readOnly ? "read-only" : "read-write",
      }));
    }
  }
}

function overlayEntries(opts: MappingContext) {
  const entries: { pointer: string; raw: unknown }[] = [];
  for (const key of ["defaultEnvConfig", "default_env_config"]) {
    if (Object.hasOwn(opts.config, key)) {
      entries.push({ pointer: importPointer("", key), raw: opts.config[key] });
    }
  }
  if (Object.hasOwn(opts.config, "env")) {
    if (isRecord(opts.config.env)) {
      opts.mark("config", "/env", "/environment");
      for (const key of ["defaultOverlay", "default_overlay"]) {
        if (Object.hasOwn(opts.config.env, key)) {
          entries.push({
            pointer: importPointer("/env", key),
            raw: opts.config.env[key],
          });
        }
      }
    } else {
      opts.refuse("config", "/env", "invalid_environment_selection");
    }
  }
  return entries;
}

function mapOverlay(opts: MappingContext) {
  const entries = overlayEntries(opts);
  const names = entries.map((entry) =>
    typeof entry.raw === "string" && OVERLAY_INPUT.test(entry.raw.trim())
      ? normalizeEnvConfigName(entry.raw)
      : null
  );
  if (names.some((name) => name === null) || new Set(names).size > 1) {
    for (const entry of entries) {
      opts.refuse(
        "config",
        entry.pointer,
        "invalid_or_conflicting_overlay_alias"
      );
    }
    return;
  }
  const overlay = names[0];
  if (overlay) {
    opts.candidate.environment = { default_overlay: overlay };
    for (const entry of entries) {
      opts.mark(
        "config",
        entry.pointer,
        "/environment/default_overlay",
        entry.raw === overlay ? "exact" : "overlay_normalized"
      );
    }
  }
}

function mapWorktree(opts: MappingContext) {
  if (!Object.hasOwn(opts.config, "worktree")) {
    return;
  }
  if (!isRecord(opts.config.worktree)) {
    opts.refuse("config", "/worktree", "invalid_worktree_policy");
    return;
  }
  opts.mark("config", "/worktree", "/worktree");
  const source = opts.config.worktree;
  const worktree: Record<string, boolean> = {};
  for (const [canonical, alias] of [
    ["auto_branch", "autoBranch"],
    ["inherit_local", "inheritLocal"],
  ] as const) {
    const keys = [canonical, alias].filter((key) => Object.hasOwn(source, key));
    const values = keys.map((key) => source[key]);
    if (
      values.some((value) => typeof value !== "boolean") ||
      new Set(values).size > 1
    ) {
      for (const key of keys) {
        opts.refuse(
          "config",
          `/worktree/${key}`,
          "invalid_or_conflicting_worktree_alias"
        );
      }
    } else if (typeof values[0] === "boolean") {
      worktree[canonical] = values[0];
      for (const key of keys) {
        opts.mark("config", `/worktree/${key}`, `/worktree/${canonical}`);
      }
    }
  }
  opts.candidate.worktree = worktree;
}

function restartPolicy(value: unknown): Record<string, unknown> | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  if (["no", "always", "unless-stopped"].includes(value)) {
    return { kind: value };
  }
  const match = RESTART.exec(value);
  if (!match) {
    return undefined;
  }
  const retries = match[1] === undefined ? undefined : Number(match[1]);
  if (
    retries !== undefined &&
    (!Number.isInteger(retries) || retries > 4_294_967_295)
  ) {
    return undefined;
  }
  return {
    kind: "on-failure",
    ...(retries === undefined ? {} : { max_retries: retries }),
  };
}

type EnvironmentReview = {
  /** Static literal entries in authored order, keyed by their import pointer segment. */
  readonly accepted: readonly (readonly [
    segment: string | number,
    key: string,
    value: string,
  ])[];
  /** Pointer segments of entries that cannot be represented as static literals. */
  readonly refused: readonly (string | number)[];
};

/**
 * Review each Compose environment entry on its own so one interpolated or
 * ambiguous entry is refused by its pointer while literal siblings stay mapped.
 * Returns undefined only when the container itself is not a map or list.
 */
function reviewEnvironment(value: unknown): EnvironmentReview | undefined {
  const entries: [string | number, string, unknown][] = [];
  if (isRecord(value)) {
    for (const [key, entry] of Object.entries(value)) {
      entries.push([key, key, entry]);
    }
  } else if (Array.isArray(value)) {
    for (const [index, item] of value.entries()) {
      if (typeof item !== "string" || !item.includes("=")) {
        entries.push([index, "", undefined]);
        continue;
      }
      const equal = item.indexOf("=");
      entries.push([index, item.slice(0, equal), item.slice(equal + 1)]);
    }
  } else {
    return undefined;
  }
  const accepted: [string | number, string, string][] = [];
  const refused: (string | number)[] = [];
  const seen = new Set<string>();
  for (const [segment, key, entry] of entries) {
    if (
      !KEY.test(key) ||
      seen.has(key) ||
      typeof entry !== "string" ||
      entry.includes("$") ||
      entry.includes("\0")
    ) {
      refused.push(segment);
    } else {
      accepted.push([segment, key, entry]);
    }
    seen.add(key);
  }
  return { accepted, refused };
}

function staticEnvironment(
  value: unknown
): Record<string, unknown> | undefined {
  const review = reviewEnvironment(value);
  if (!review || review.refused.length > 0) {
    return undefined;
  }
  const result: Record<string, unknown> = Object.create(null);
  for (const [, key, entry] of review.accepted) {
    result[key] = { default: entry };
  }
  return result;
}

function staticText(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    !value.includes("$") &&
    !value.includes("\0")
  );
}
function composeWordSpace(character: string | undefined): boolean {
  return (
    character === " " ||
    character === "\t" ||
    character === "\n" ||
    character === "\r"
  );
}
function composeWordQuote(character: string): character is "'" | '"' {
  return character === "'" || character === '"';
}
function composeWordControl(
  character: string,
  quote: string | undefined
): boolean {
  return quote === undefined && "&|;<>`()".includes(character);
}
function composeWordBoundary(
  character: string,
  quote: string | undefined
): boolean {
  return quote === undefined && composeWordSpace(character);
}
function composeWordEscape(
  character: string,
  quote: string | undefined
): boolean {
  return character === "\\" && quote !== "'";
}
function validComposeWordCharacter(
  character: string | undefined
): character is string {
  return character !== undefined && character !== "\0";
}
/** Finite Compose exec-word subset; unquoted shell operators refuse rather than truncate argv. */
function composeWord(
  value: string,
  start: number
): { readonly word: string; readonly next: number } | undefined {
  let word = "";
  let quote: "'" | '"' | undefined;
  let index = start;
  while (index < value.length) {
    const character = value[index];
    if (!validComposeWordCharacter(character)) {
      return undefined;
    }
    if (composeWordEscape(character, quote)) {
      const next = value[index + 1];
      if (!validComposeWordCharacter(next)) {
        return undefined;
      }
      word += next;
      index += 2;
      continue;
    }
    if (character === quote) {
      quote = undefined;
    } else if (quote === undefined && composeWordQuote(character)) {
      quote = character;
    } else if (composeWordBoundary(character, quote)) {
      return { word, next: index };
    } else if (composeWordControl(character, quote)) {
      return undefined;
    } else {
      word += character;
    }
    index++;
  }
  return quote ? undefined : { word, next: index };
}
function composeStringWords(value: string): string[] | undefined {
  const words: string[] = [];
  let index = 0;
  while (index < value.length) {
    if (composeWordSpace(value[index])) {
      index++;
      continue;
    }
    const parsed = composeWord(value, index);
    if (!parsed) {
      return undefined;
    }
    words.push(parsed.word);
    index = parsed.next;
  }
  return words;
}
function argv(value: unknown, empty: boolean): unknown {
  let parts = value;
  if (typeof value === "string") {
    if (literalComposeArg(value) === undefined) {
      return undefined;
    }
    parts = composeStringWords(value);
  }
  if (
    !Array.isArray(parts) ||
    (!empty && parts.length === 0) ||
    (parts.length > 0 && parts[0] === "")
  ) {
    return undefined;
  }
  const exec: string[] = [];
  for (const part of parts) {
    const decoded = literalComposeArg(part);
    if (decoded === undefined) {
      return undefined;
    }
    exec.push(decoded);
  }
  return { exec };
}
const SERVICE_RULES: Readonly<Record<string, (value: unknown) => unknown>> = {
  image: (value) => (staticText(value) ? value : undefined),
  working_dir: (value) => (staticText(value) ? value : undefined),
  command: (value) => argv(value, false),
  entrypoint: (value) => argv(value, true),
  init: (value) => (typeof value === "boolean" ? value : undefined),
  pull_policy: (value) =>
    typeof value === "string" && ["always", "never", "missing"].includes(value)
      ? value
      : undefined,
  restart: restartPolicy,
  stop_signal: (value) => (staticText(value) ? value : undefined),
  stop_grace_period: (value) => (staticText(value) ? value : undefined),
  environment: staticEnvironment,
  profiles: (value) =>
    Array.isArray(value) &&
    value.length > 0 &&
    value.every((name) => typeof name === "string" && NAME.test(name))
      ? [...value]
      : undefined,
};

function applyServiceValue(
  service: Record<string, unknown>,
  key: string,
  value: unknown
): string {
  if (key === "stop_signal" || key === "stop_grace_period") {
    const field = key === "stop_signal" ? "signal" : "grace";
    const shutdown = isRecord(service.shutdown) ? service.shutdown : {};
    shutdown[field] = value;
    service.shutdown = shutdown;
    return `shutdown/${field}`;
  }
  const property = key === "working_dir" ? "working_directory" : key;
  service[property] = value;
  return property;
}

function serviceMappingCode(key: string, raw: unknown): string {
  if (key === "environment") {
    return "managed_fallback";
  }
  if ((key === "command" || key === "entrypoint") && typeof raw === "string") {
    return "compose_string_exec_argv";
  }
  if (
    (key === "command" || key === "entrypoint") &&
    Array.isArray(raw) &&
    raw.some((part) => typeof part === "string" && part.includes("$$"))
  ) {
    return "escaped_dollar_literal";
  }
  return "exact";
}

function markServiceValue(opts: {
  readonly mark: MappingContext["mark"];
  readonly key: string;
  readonly raw: unknown;
  readonly pointer: string;
  readonly target: string;
}): void {
  const code = serviceMappingCode(opts.key, opts.raw);
  opts.mark("compose", opts.pointer, opts.target, "exact", true);
  if (code === "exact") {
    return;
  }
  if (code === "managed_fallback") {
    opts.mark("compose", opts.pointer, opts.target, code, true);
    return;
  }
  opts.mark("compose", opts.pointer, opts.target, code);
  if (Array.isArray(opts.raw)) {
    for (const [index, part] of opts.raw.entries()) {
      if (typeof part === "string" && part.includes("$$")) {
        opts.mark(
          "compose",
          importPointer(opts.pointer, String(index)),
          `${opts.target}/exec/${index}`,
          code
        );
      }
    }
  }
}

function mapServiceReadiness(
  opts: Pick<MappingContext, "mark" | "refuse"> & {
    readonly service: Record<string, unknown>;
    readonly key: string;
    readonly raw: unknown;
    readonly servicePointer: string;
    readonly targetPointer: string;
    readonly jobs: ReadonlySet<string>;
    readonly job: boolean;
  }
): boolean {
  if (opts.key !== "depends_on" && opts.key !== "healthcheck") {
    return false;
  }
  const pointer = importPointer(opts.servicePointer, opts.key);
  if (opts.job && opts.key === "healthcheck") {
    opts.refuse("compose", pointer, "job_healthcheck_unsupported");
    return true;
  }
  const value =
    opts.key === "depends_on"
      ? mapLegacyComposeDependencies(opts.raw, opts.jobs)
      : mapLegacyComposeHealthcheck(opts.raw);
  if (value === undefined) {
    opts.refuse(
      "compose",
      pointer,
      opts.key === "depends_on" &&
        legacyComposeMixedJobDependency({ value: opts.raw, jobs: opts.jobs })
        ? "mixed_job_service_dependency"
        : "dependency_or_health_contract_unsupported"
    );
  } else {
    const property = opts.key === "depends_on" ? "depends_on" : "readiness";
    opts.service[property] = value;
    opts.mark(
      "compose",
      pointer,
      `${opts.targetPointer}/${property}`,
      "compose_readiness_contract",
      true
    );
  }
  return true;
}

function mapServiceReadinessFields(
  opts: Pick<MappingContext, "mark" | "refuse"> & {
    readonly source: Record<string, unknown>;
    readonly pointer: string;
    readonly service: Record<string, unknown>;
    readonly targetPointer: string;
    readonly jobs: ReadonlySet<string>;
    readonly job: boolean;
  }
) {
  for (const key of ["depends_on", "healthcheck"]) {
    if (Object.hasOwn(opts.source, key)) {
      mapServiceReadiness({
        ...opts,
        key,
        raw: opts.source[key],
        servicePointer: opts.pointer,
      });
    }
  }
}

function commandPresence(
  key: string,
  raw: unknown
): "image_default" | "empty_command_unrepresentable" | undefined {
  if (key !== "command" && key !== "entrypoint") {
    return undefined;
  }
  if (raw === null) {
    return "image_default";
  }
  if (
    key === "command" &&
    typeof raw === "string" &&
    composeStringWords(raw)?.length === 0
  ) {
    return "empty_command_unrepresentable";
  }
  return undefined;
}

type WorkloadMappingContext = Pick<MappingContext, "mark" | "refuse"> & {
  readonly source: Record<string, unknown>;
  readonly pointer: string;
  readonly profiles: Set<string>;
  readonly targetPointer: string;
  readonly jobs: ReadonlySet<string>;
  readonly job: boolean;
  readonly buildPreview: boolean;
};

/**
 * When a Compose environment container is well formed but some entries are
 * not static literals, refuse exactly those entries by pointer and keep the
 * literal siblings mapped. The import stays incomplete; no candidate is exposed.
 * Returns false when no per-entry refusal applies.
 */
function refuseEnvironmentEntries(
  opts: Pick<WorkloadMappingContext, "mark" | "refuse" | "targetPointer"> & {
    readonly raw: unknown;
    readonly pointer: string;
  }
): boolean {
  const review = reviewEnvironment(opts.raw);
  if (!review || review.refused.length === 0) {
    return false;
  }
  const target = `${opts.targetPointer}/environment`;
  opts.mark("compose", opts.pointer, target, "managed_fallback");
  for (const [segment] of review.accepted) {
    opts.mark(
      "compose",
      importPointer(opts.pointer, segment),
      target,
      "managed_fallback",
      true
    );
  }
  for (const segment of review.refused) {
    opts.refuse(
      "compose",
      importPointer(opts.pointer, segment),
      "invalid_or_ambiguous_value"
    );
  }
  return true;
}

function mapServiceRule(
  opts: WorkloadMappingContext & {
    readonly service: Record<string, unknown>;
    readonly key: string;
    readonly raw: unknown;
  }
) {
  const { key, raw, service } = opts;
  const pointer = importPointer(opts.pointer, key);
  if (opts.job && key === "restart" && raw !== "no") {
    opts.refuse("compose", pointer, "job_restart_policy_unsupported");
    return;
  }
  const presence = commandPresence(key, raw);
  if (presence === "image_default") {
    opts.mark("compose", pointer, "", "image_default");
    return;
  }
  if (presence === "empty_command_unrepresentable") {
    opts.refuse("compose", pointer, "empty_command_unrepresentable");
    return;
  }
  if (key === "environment" && refuseEnvironmentEntries({ ...opts, pointer })) {
    return;
  }
  let value = SERVICE_RULES[key]?.(raw);
  if (
    key === "pull_policy" &&
    opts.buildPreview &&
    Object.hasOwn(opts.source, "build")
  ) {
    value = raw === "build" ? raw : undefined;
  }
  if (value === undefined) {
    opts.refuse("compose", pointer, "invalid_or_ambiguous_value");
    return;
  }
  const property = applyServiceValue(service, key, value);
  markServiceValue({
    mark: opts.mark,
    key,
    raw,
    pointer,
    target: `${opts.targetPointer}/${property}`,
  });
  if (key === "profiles" && Array.isArray(value)) {
    for (const name of value) {
      if (typeof name === "string") {
        opts.profiles.add(name);
      }
    }
  }
}

function mapService(opts: WorkloadMappingContext) {
  const service: Record<string, unknown> = {};
  const hasBuild = Object.hasOwn(opts.source, "build");
  opts.mark(
    "compose",
    opts.pointer,
    opts.targetPointer,
    opts.job ? "compose_completion_job" : "exact"
  );
  mapServiceReadinessFields({ ...opts, service });
  if (Object.hasOwn(opts.source, "labels")) {
    if (legacyComposeOneShotMarker(opts.source.labels)) {
      opts.mark(
        "compose",
        `${opts.pointer}/labels`,
        opts.targetPointer,
        "compose_one_shot_job",
        true
      );
    } else {
      opts.refuse(
        "compose",
        `${opts.pointer}/labels`,
        "one_shot_label_contract_unsupported"
      );
    }
  }
  for (const [key, raw] of Object.entries(opts.source)) {
    if (!Object.hasOwn(SERVICE_RULES, key)) {
      continue;
    }
    mapServiceRule({ ...opts, service, key, raw });
  }
  if (opts.buildPreview && hasBuild) {
    mapServiceBuild({ ...opts, service });
  }
  if (
    !(Object.hasOwn(opts.source, "image") || (opts.buildPreview && hasBuild))
  ) {
    opts.refuse(
      "compose",
      `${opts.pointer}/image`,
      "image_required_in_first_slice"
    );
  }
  return service;
}

function mapServiceBuild(
  opts: Pick<
    WorkloadMappingContext,
    "mark" | "refuse" | "source" | "pointer" | "targetPointer"
  > & {
    readonly service: Record<string, unknown>;
  }
): void {
  const pointer = importPointer(opts.pointer, "build");
  const targetPointer = importPointer(opts.targetPointer, "build");
  if (Object.hasOwn(opts.source, "image")) {
    opts.refuse("compose", pointer, "image_build_exclusive");
    opts.refuse(
      "compose",
      importPointer(opts.pointer, "image"),
      "image_build_exclusive"
    );
    return;
  }
  const mapped = mapLegacyComposeBuild(opts.source.build);
  if (!mapped) {
    opts.refuse("compose", pointer, "invalid_or_unsupported_build");
    return;
  }
  opts.service.build = mapped.build;
  for (const field of mapped.fields) {
    opts.mark(
      "compose",
      field.source === "" ? pointer : importPointer(pointer, field.source),
      field.target === ""
        ? targetPointer
        : importPointer(targetPointer, field.target),
      field.code
    );
  }
}

function refuseUndeclaredJobTargets(
  opts: Pick<MappingContext, "refuse"> & {
    readonly services: Record<string, unknown>;
    readonly source: Record<string, unknown>;
    readonly pointer: string;
  }
) {
  if (!Object.hasOwn(opts.source, "depends_on")) {
    return;
  }
  for (const target of legacyComposeCompletedJobTargets(
    opts.source.depends_on
  )) {
    if (!Object.hasOwn(opts.services, target)) {
      opts.refuse(
        "compose",
        importPointer(`${opts.pointer}/depends_on`, target),
        "undeclared_job_target"
      );
    }
  }
}

function refuseUnqualifiedJobAdoption(
  opts: Pick<MappingContext, "refuse"> & {
    readonly job: boolean;
    readonly jobPreview: boolean;
    readonly pointer: string;
  }
) {
  if (opts.job && !opts.jobPreview) {
    opts.refuse("compose", opts.pointer, "completed_job_adoption_unqualified");
  }
}

function mapServices(
  opts: Pick<MappingContext, "mark" | "refuse" | "candidate"> & {
    readonly source: unknown;
    readonly buildPreview: boolean;
    readonly jobPreview: boolean;
  }
) {
  if (!(isRecord(opts.source) && Object.keys(opts.source).length)) {
    opts.refuse("compose", "/services", "services_required");
    return;
  }
  opts.mark("compose", "/services", "/services");
  const services: Record<string, unknown> = Object.create(null);
  const jobs: Record<string, unknown> = Object.create(null);
  const jobNames = legacyComposeJobNames(opts.source);
  const profiles = new Set<string>();
  for (const [name, source] of Object.entries(opts.source)) {
    const pointer = importPointer("/services", name);
    if (isRecord(source)) {
      const job = jobNames.has(name);
      const targetPointer = importPointer(job ? "/jobs" : "/services", name);
      const workload = mapService({
        ...opts,
        source,
        pointer,
        targetPointer,
        profiles,
        job,
        jobs: jobNames,
      });
      (job ? jobs : services)[name] = workload;
      refuseUnqualifiedJobAdoption({
        job,
        jobPreview: opts.jobPreview,
        pointer,
        refuse: opts.refuse,
      });
      refuseUndeclaredJobTargets({
        ...opts,
        services: opts.source,
        source,
        pointer,
      });
      if (!NAME.test(name)) {
        opts.refuse("compose", pointer, "invalid_service_name_first_slice");
      }
    } else {
      opts.refuse("compose", pointer, "invalid_service");
    }
  }
  opts.candidate.services = services;
  if (Object.keys(jobs).length) {
    opts.candidate.jobs = jobs;
    opts.mark("compose", "/services", "", "compose_workload_namespaces");
  }
  if (profiles.size) {
    opts.candidate.profiles = [...profiles].sort();
  }
}

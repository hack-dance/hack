import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkHostCaBundleHint } from "../src/commands/doctor.ts";
import { renderInternalOverride } from "../src/commands/project.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import { doctorMetadata } from "../src/lib/doctor-metadata.ts";
import {
  composeServiceEnvironmentKeys,
  HOST_CA_BUNDLE_CONTAINER_PATH,
  HOST_CA_VARIABLES,
  type HostCaBundleSetting,
  hostCaBundleEnvironment,
  hostCaBundleHint,
  hostCaBundleNativeNotice,
  mergePemBundles,
  parseHostCaBundleSetting,
  pemCertificates,
  prepareHostCaBundleMount,
  selectHostCaBundleSource,
  withHostCaBundleRequest,
} from "../src/lib/host-ca-bundle.ts";
import { restoreEnv } from "./helpers/env.ts";

/** A PEM block with a distinct body; the module never decodes it. */
function pem(label: string): string {
  const body = Buffer.from(`certificate ${label}`.padEnd(48, "."))
    .toString("base64")
    .replace(/(.{32})/g, "$1\n");
  return `-----BEGIN CERTIFICATE-----\n${body}\n-----END CERTIFICATE-----\n`;
}

const PUBLIC_ROOT = pem("public root");
const PROXY_CA = pem("sandbox egress ca");
const LOCAL_CA = pem("hack local ca");
const SYSTEM_ROOT = pem("system root");

let root = "";
let savedConfigPath: string | undefined;

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "hack-host-ca-"));
  savedConfigPath = process.env.HACK_GLOBAL_CONFIG_PATH;
  // No global config: the setting is unset unless a test requests one.
  process.env.HACK_GLOBAL_CONFIG_PATH = join(root, "hack.config.json");
});

afterEach(async () => {
  restoreEnv("HACK_GLOBAL_CONFIG_PATH", savedConfigPath);
  await rm(root, { recursive: true, force: true });
});

async function prepare(opts: {
  readonly setting: HostCaBundleSetting;
  readonly env?: Record<string, string>;
  readonly localCaPath?: string | null;
  readonly systemBundleCandidates?: readonly string[];
}) {
  return await withHostCaBundleRequest(opts.setting, () =>
    prepareHostCaBundleMount({
      localCaPath: opts.localCaPath ?? null,
      env: opts.env ?? {},
      hackHome: join(root, "hack-home"),
      systemBundleCandidates: opts.systemBundleCandidates ?? [],
    })
  );
}

async function refusalOf(run: () => Promise<unknown>): Promise<HackCliError> {
  try {
    await run();
  } catch (error) {
    if (error instanceof HackCliError) {
      return error;
    }
    throw error;
  }
  throw new Error("expected a refusal");
}

async function storedBundles(): Promise<string[]> {
  return await readdir(join(root, "hack-home", "host-ca-bundles")).catch(
    () => []
  );
}

describe("containers.host_ca_bundle values", () => {
  test("off, auto and paths parse; booleans read as off and auto", () => {
    expect(parseHostCaBundleSetting("off")).toEqual({ mode: "off" });
    expect(parseHostCaBundleSetting(" AUTO ")).toEqual({ mode: "auto" });
    expect(parseHostCaBundleSetting(false)).toEqual({ mode: "off" });
    expect(parseHostCaBundleSetting(true)).toEqual({ mode: "auto" });
    expect(parseHostCaBundleSetting("/etc/ssl/corp.pem")).toEqual({
      mode: "path",
      path: "/etc/ssl/corp.pem",
    });
    expect(
      parseHostCaBundleSetting("~/corp.pem", { home: "/fixture-home" })
    ).toEqual({ mode: "path", path: "/fixture-home/corp.pem" });
  });

  test("a relative path is refused in config and resolved for the flag", () => {
    expect(() => parseHostCaBundleSetting("certs/corp.pem")).toThrow(
      "must be absolute"
    );
    expect(
      parseHostCaBundleSetting("certs/corp.pem", { cwd: "/work" })
    ).toEqual({ mode: "path", path: "/work/certs/corp.pem" });
    for (const bad of [42, null, "", "  "]) {
      expect(() => parseHostCaBundleSetting(bad)).toThrow(
        "containers.host_ca_bundle must be off, auto or the path"
      );
    }
  });
});

describe("host CA bundle source", () => {
  test("off selects nothing, whatever the host sets", () => {
    expect(
      selectHostCaBundleSource({
        setting: { mode: "off" },
        env: { SSL_CERT_FILE: "/host/ca.pem" },
      })
    ).toBeNull();
  });

  test("auto reads SSL_CERT_FILE first, then NODE_EXTRA_CA_CERTS", () => {
    expect(
      selectHostCaBundleSource({
        setting: { mode: "auto" },
        env: {
          SSL_CERT_FILE: "/host/ca.pem",
          NODE_EXTRA_CA_CERTS: "/host/extra.pem",
        },
      })
    ).toEqual({
      path: "/host/ca.pem",
      variable: "SSL_CERT_FILE",
      semantics: "replace",
    });
    expect(
      selectHostCaBundleSource({
        setting: { mode: "auto" },
        env: { SSL_CERT_FILE: " ", NODE_EXTRA_CA_CERTS: "/host/extra.pem" },
      })
    ).toEqual({
      path: "/host/extra.pem",
      variable: "NODE_EXTRA_CA_CERTS",
      semantics: "append",
    });
    expect(
      selectHostCaBundleSource({ setting: { mode: "auto" }, env: {} })
    ).toBeNull();
  });

  test("auto skips a variable that names Hack's own trust files", () => {
    expect(
      selectHostCaBundleSource({
        setting: { mode: "auto" },
        env: {
          SSL_CERT_FILE: "/h/.hack/caddy/pki/caddy-host-trust-bundle.pem",
          NODE_EXTRA_CA_CERTS: "/h/.hack/caddy/pki/caddy-local-authority.crt",
        },
        ownPaths: [
          "/h/.hack/caddy/pki/caddy-host-trust-bundle.pem",
          "/h/.hack/caddy/pki/caddy-local-authority.crt",
        ],
      })
    ).toBeNull();
  });

  test("an explicit path wins over the host variables", () => {
    expect(
      selectHostCaBundleSource({
        setting: { mode: "path", path: "/corp/ca.pem" },
        env: { SSL_CERT_FILE: "/host/ca.pem" },
      })
    ).toEqual({ path: "/corp/ca.pem", variable: null, semantics: "replace" });
  });
});

describe("PEM merge", () => {
  test("keeps order, drops duplicates and text between certificates", () => {
    const merged = mergePemBundles([
      `# Public root\n${PUBLIC_ROOT}\n${PROXY_CA}`,
      `${PROXY_CA.replace(/\n/g, "\r\n")}${LOCAL_CA}`,
    ]);
    expect(pemCertificates(merged)).toHaveLength(3);
    expect(merged).not.toContain("# Public root");
    expect(merged.indexOf(PUBLIC_ROOT.trim())).toBe(0);
    expect(merged.endsWith(`${LOCAL_CA.trim()}\n`)).toBe(true);
    expect(mergePemBundles(["not a certificate"])).toBe("");
  });
});

describe("the bundle a start mounts", () => {
  test("off and an unset setting write nothing", async () => {
    await writeFile(join(root, "ca.pem"), PROXY_CA);
    const env = { SSL_CERT_FILE: join(root, "ca.pem") };
    expect(await prepare({ setting: { mode: "off" }, env })).toBeNull();
    // No request and no global config: the default is off.
    expect(
      await prepareHostCaBundleMount({
        localCaPath: null,
        env,
        hackHome: join(root, "hack-home"),
      })
    ).toBeNull();
    expect(await storedBundles()).toEqual([]);
  });

  test("auto with no host variable is not a refusal and writes nothing", async () => {
    expect(await prepare({ setting: { mode: "auto" }, env: {} })).toBeNull();
    expect(await storedBundles()).toEqual([]);
  });

  test("auto copies the SSL_CERT_FILE bundle with Hack's local CA", async () => {
    const hostBundle = join(root, "ca-bundle.crt");
    const localCa = join(root, "caddy-local-authority.crt");
    await writeFile(hostBundle, `${PUBLIC_ROOT}${PROXY_CA}`);
    await writeFile(localCa, LOCAL_CA);
    const mount = await prepare({
      setting: { mode: "auto" },
      env: { SSL_CERT_FILE: hostBundle },
      localCaPath: localCa,
    });
    expect(mount).toMatchObject({
      complete: true,
      certificates: 3,
      source: { variable: "SSL_CERT_FILE", path: hostBundle },
    });
    const hostPath = mount?.hostPath ?? "";
    expect(
      hostPath.startsWith(join(root, "hack-home", "host-ca-bundles"))
    ).toBe(true);
    expect(await readFile(hostPath, "utf8")).toBe(
      `${PUBLIC_ROOT.trim()}\n${PROXY_CA.trim()}\n${LOCAL_CA.trim()}\n`
    );
    // A container's non-root user reads the mounted copy.
    expect((await stat(hostPath)).mode & 0o777).toBe(0o644);
  });

  test("the copy is 0644 under a strict umask, and a 0600 copy is repaired", async () => {
    const hostBundle = join(root, "ca-bundle.crt");
    await writeFile(hostBundle, PROXY_CA);
    const previous = process.umask(0o077);
    let hostPath = "";
    try {
      const mount = await prepare({
        setting: { mode: "auto" },
        env: { SSL_CERT_FILE: hostBundle },
      });
      hostPath = mount?.hostPath ?? "";
    } finally {
      process.umask(previous);
    }
    expect((await stat(hostPath)).mode & 0o777).toBe(0o644);
    // An unchanged copy is not rewritten; its mode is still checked.
    await chmod(hostPath, 0o600);
    await prepare({
      setting: { mode: "auto" },
      env: { SSL_CERT_FILE: hostBundle },
    });
    expect((await stat(hostPath)).mode & 0o777).toBe(0o644);
  });

  test("the copy is named by content: unchanged is reused, changed is new", async () => {
    const hostBundle = join(root, "ca-bundle.crt");
    await writeFile(hostBundle, PROXY_CA);
    const request = {
      setting: { mode: "path", path: hostBundle },
    } as const;
    const first = await prepare(request);
    const again = await prepare(request);
    expect(again?.hostPath).toBe(first?.hostPath ?? "");
    await writeFile(hostBundle, `${PROXY_CA}${PUBLIC_ROOT}`);
    const changed = await prepare(request);
    expect(changed?.hostPath).not.toBe(first?.hostPath ?? "");
    // The earlier copy stays: a running container may still mount it.
    expect(await storedBundles()).toHaveLength(2);
  });

  test("a missing bundle is a named refusal, not a silent skip", async () => {
    const missing = join(root, "gone", "ca.pem");
    const fromVariable = await refusalOf(() =>
      prepare({ setting: { mode: "auto" }, env: { SSL_CERT_FILE: missing } })
    );
    expect(fromVariable.code).toBe("E_CONFIG_INVALID");
    expect(fromVariable.detail).toEqual({
      reason: "host_ca_bundle_missing",
      path: missing,
      variable: "SSL_CERT_FILE",
      setting: "flag",
    });
    expect(fromVariable.message).toContain("host_ca_bundle_missing");
    expect(fromVariable.message).toContain(`SSL_CERT_FILE names ${missing}`);
    expect(fromVariable.message).toContain("No service was started or changed");

    const explicit = await refusalOf(() =>
      prepare({ setting: { mode: "path", path: missing } })
    );
    expect(explicit.detail).toMatchObject({
      reason: "host_ca_bundle_missing",
      variable: null,
    });
    expect(await storedBundles()).toEqual([]);
  });

  test("a directory and a file without certificates are refused by name", async () => {
    await mkdir(join(root, "certs"));
    await writeFile(join(root, "notes.txt"), "no certificates here\n");
    expect(
      (
        await refusalOf(() =>
          prepare({ setting: { mode: "path", path: join(root, "certs") } })
        )
      ).detail
    ).toMatchObject({ reason: "host_ca_bundle_not_a_file" });
    expect(
      (
        await refusalOf(() =>
          prepare({ setting: { mode: "path", path: join(root, "notes.txt") } })
        )
      ).detail
    ).toMatchObject({ reason: "host_ca_bundle_not_pem" });
    expect(await storedBundles()).toEqual([]);
  });

  test("NODE_EXTRA_CA_CERTS is completed with the system bundle", async () => {
    const extra = join(root, "extra.pem");
    const system = join(root, "system.pem");
    await writeFile(extra, PROXY_CA);
    await writeFile(system, SYSTEM_ROOT);
    const mount = await prepare({
      setting: { mode: "auto" },
      env: { NODE_EXTRA_CA_CERTS: extra },
      systemBundleCandidates: [join(root, "absent.pem"), system],
    });
    expect(mount).toMatchObject({ complete: true, certificates: 2 });
    expect(await readFile(mount?.hostPath ?? "", "utf8")).toBe(
      `${SYSTEM_ROOT.trim()}\n${PROXY_CA.trim()}\n`
    );
  });

  test("NODE_EXTRA_CA_CERTS without a system bundle stays append-only", async () => {
    const extra = join(root, "extra.pem");
    await writeFile(extra, PROXY_CA);
    const mount = await prepare({
      setting: { mode: "auto" },
      env: { NODE_EXTRA_CA_CERTS: extra },
      systemBundleCandidates: [join(root, "absent.pem")],
    });
    expect(mount).toMatchObject({ complete: false, certificates: 1 });
    expect(hostCaBundleEnvironment({ complete: false })).toEqual({
      NODE_EXTRA_CA_CERTS: HOST_CA_BUNDLE_CONTAINER_PATH,
    });
  });
});

describe("generated Compose override", () => {
  const base = {
    services: [
      { name: "api", enableInternalDns: true },
      { name: "worker", enableInternalDns: false },
    ],
    dnsServer: null,
    extraHosts: {},
    caPath: "/h/pki/caddy-local-authority.crt",
    trustBundlePath: "/h/pki/caddy-host-trust-bundle.pem",
  } as const;
  const hostCa = {
    hostPath: "/h/host-ca-bundles/0123456789abcdef.pem",
    complete: true,
  } as const;
  const mountLine = `${hostCa.hostPath}:${HOST_CA_BUNDLE_CONTAINER_PATH}:ro`;

  function parsed(yaml: string): Record<
    string,
    {
      volumes?: string[];
      environment?: Record<string, string>;
    }
  > {
    return (Bun.YAML.parse(yaml) as { services: never }).services;
  }

  test("off: the override is byte-identical and holds no host CA", () => {
    const before = renderInternalOverride(base);
    expect(renderInternalOverride({ ...base, hostCa: null })).toBe(before);
    expect(before).not.toContain("host-ca-bundle");
    expect(before).toContain("SSL_CERT_FILE: /etc/hack/ca/trust-bundle.pem");
  });

  test("on: every service gets the read-only mount and the five variables", () => {
    const services = parsed(renderInternalOverride({ ...base, hostCa }));
    expect(Object.keys(services)).toEqual(["api", "worker"]);
    for (const service of Object.values(services)) {
      expect(service.volumes).toContain(mountLine);
      // Hack's own CA stays mounted for HACK_LOCAL_CA_CERT.
      expect(service.volumes).toContain(
        "/h/pki/caddy-local-authority.crt:/etc/hack/ca/caddy-local-authority.crt:ro"
      );
      for (const variable of HOST_CA_VARIABLES) {
        expect(service.environment?.[variable]).toBe(
          HOST_CA_BUNDLE_CONTAINER_PATH
        );
      }
      expect(service.environment?.HACK_LOCAL_CA_CERT).toBe(
        "/etc/hack/ca/caddy-local-authority.crt"
      );
    }
  });

  test("on without internal TLS: only the host CA mount and variables", () => {
    const services = parsed(
      renderInternalOverride({
        ...base,
        caPath: null,
        trustBundlePath: null,
        hostCa,
      })
    );
    expect(services.api).toEqual({
      volumes: [mountLine],
      environment: Object.fromEntries(
        HOST_CA_VARIABLES.map((variable) => [
          variable,
          HOST_CA_BUNDLE_CONTAINER_PATH,
        ])
      ),
    });
  });

  test("a service that sets its own value keeps it", () => {
    const services = parsed(
      renderInternalOverride({
        ...base,
        services: [
          {
            name: "api",
            enableInternalDns: true,
            environmentKeys: composeServiceEnvironmentKeys({
              environment: { SSL_CERT_FILE: "/app/own.pem", PORT: "3000" },
            }),
          },
          {
            name: "worker",
            enableInternalDns: false,
            environmentKeys: composeServiceEnvironmentKeys({
              environment: ["NODE_EXTRA_CA_CERTS=/app/extra.pem", "DEBUG"],
            }),
          },
        ],
        hostCa,
      })
    );
    // Compose merges environment per key, so a key the override leaves out
    // reaches the container with the project file's value.
    expect(services.api?.environment).not.toHaveProperty("SSL_CERT_FILE");
    expect(services.api?.environment?.NODE_EXTRA_CA_CERTS).toBe(
      HOST_CA_BUNDLE_CONTAINER_PATH
    );
    expect(services.api?.environment?.CURL_CA_BUNDLE).toBe(
      HOST_CA_BUNDLE_CONTAINER_PATH
    );
    expect(services.worker?.environment).not.toHaveProperty(
      "NODE_EXTRA_CA_CERTS"
    );
    expect(services.worker?.environment?.SSL_CERT_FILE).toBe(
      HOST_CA_BUNDLE_CONTAINER_PATH
    );
    expect(services.api?.volumes).toContain(mountLine);
  });

  test("an incomplete bundle leaves the replace-semantics variables alone", () => {
    const services = parsed(
      renderInternalOverride({
        ...base,
        hostCa: { ...hostCa, complete: false },
      })
    );
    expect(services.api?.environment?.NODE_EXTRA_CA_CERTS).toBe(
      HOST_CA_BUNDLE_CONTAINER_PATH
    );
    expect(services.api?.environment?.SSL_CERT_FILE).toBe(
      "/etc/hack/ca/trust-bundle.pem"
    );
  });

  test("environment keys are read from the mapping and the list form", () => {
    expect(
      composeServiceEnvironmentKeys({ environment: { A: "1", B: null } })
    ).toEqual(["A", "B"]);
    expect(
      composeServiceEnvironmentKeys({ environment: ["A=1", "B", " C =x=y", 7] })
    ).toEqual(["A", "B", "C"]);
    expect(composeServiceEnvironmentKeys({ image: "x" })).toEqual([]);
    expect(composeServiceEnvironmentKeys(null)).toEqual([]);
  });
});

describe("doctor hint and native notice", () => {
  test("hints only when the host names its own bundle and the setting is off", () => {
    const hint = hostCaBundleHint({
      setting: { mode: "off" },
      env: { SSL_CERT_FILE: "/host/ca.pem" },
    });
    expect(hint).toContain("Host sets SSL_CERT_FILE");
    expect(hint).toContain(
      "hack config set --global containers.host_ca_bundle auto"
    );
    expect(hint).not.toContain("\n");
    expect(
      hostCaBundleHint({
        setting: { mode: "auto" },
        env: { SSL_CERT_FILE: "/host/ca.pem" },
      })
    ).toBeNull();
    expect(hostCaBundleHint({ setting: { mode: "off" }, env: {} })).toBeNull();
    expect(
      hostCaBundleHint({
        setting: { mode: "off" },
        env: { SSL_CERT_FILE: "/h/pki/caddy-host-trust-bundle.pem" },
        ownPaths: ["/h/pki/caddy-host-trust-bundle.pem"],
      })
    ).toBeNull();
  });

  test("the doctor row is informational and shown on its own line", async () => {
    expect(await checkHostCaBundleHint(async () => null)).toBeNull();
    expect(await checkHostCaBundleHint(async () => "Host sets X")).toEqual({
      name: "host ca bundle",
      status: "ok",
      message: "Host sets X",
      standaloneSummary: true,
    });
    // A setting that cannot be read is `hack up`'s refusal, not a doctor row.
    expect(
      await checkHostCaBundleHint(() => Promise.reject(new Error("bad")))
    ).toBeNull();
    expect(doctorMetadata({ id: "host ca bundle" })).toMatchObject({
      area: "certificates",
      scope: "machine",
    });
  });

  test("the native notice names the reason", () => {
    expect(
      hostCaBundleNativeNotice({
        path: "/host/ca.pem",
        variable: "SSL_CERT_FILE",
        semantics: "replace",
      })
    ).toContain("host_ca_bundle_native_unsupported");
  });
});

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  closeSync,
  ftruncateSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
  writeSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parse as parseYaml } from "yaml";
import {
  activeFields,
  BLOB_SHA256,
  caddyProblem,
  compose,
  contentDigest,
  DEPENDENCY_SERVER,
  executorErrorCode,
  foregroundReadyRun,
  HTTPS_ROUTE_HOST,
  httpsRouteRequest,
  INERT_RECORD_FIELDS,
  INERT_RUNNING_RESOURCES,
  inertField,
  isExecutor,
  kernelProviderMemory,
  main,
  matchesDevelopmentDiskBudget,
  nativeCaRoot,
  type Options,
  parseCpuTime,
  parseFootprint,
  parseOptions,
  parseProcessRows,
  parseTopMemory,
  providerProcesses,
  Qualification,
  qualificationInputSizes,
  RELAY_CYCLES_SCRIPT,
  readJson,
  readyData,
  rootProblem,
  sourceTemplatePins,
  stoppedFixtureVolume,
  terminalRuntimeErrorCode,
  warmPhases,
} from "../scripts/qualify-provider-pin.ts";
import { parseNativeHttpsSelection } from "../src/backends/native-project-start.ts";
import { formatNativeStartupLogReport } from "../src/backends/native-startup-logs.ts";
import { selectNativeComposeProject } from "../src/lib/native-compose-selection.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const repository = resolve(import.meta.dir, "..");

test("relay qualification requires all 256 valid downloads", () => {
  const run = (fault: string) =>
    spawnSyncBounded([
      "/bin/sh",
      "-c",
      `wget() {
        if [ "$cycle" -eq 256 ] && [ "$fault" = fetch ]; then return 1; fi
        printf '%s\\n' "$cycle" > "$5"
      }
      sha256sum() {
        IFS= read -r n < "$1"
        if [ "$n" -eq 256 ] && [ "$fault" = digest ]; then
          printf 'invalid  %s\\n' "$1"
        else
          printf '%s  %s\\n' '${BLOB_SHA256}' "$1"
        fi
      }
      fault=$1
      ${RELAY_CYCLES_SCRIPT}`,
      "relay-test",
      fault,
    ]);

  const complete = run("none");
  expect(complete.exitCode).toBe(0);
  expect(complete.stdout.toString()).toBe("256\n");

  const failed = run("fetch");
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr.toString()).toContain(
    "relay cycle 256: download failed"
  );

  const corrupt = run("digest");
  expect(corrupt.exitCode).toBe(1);
  expect(corrupt.stderr.toString()).toContain(
    "relay cycle 256: payload digest mismatch"
  );
});
const digest = `sha256:${"a".repeat(64)}`;
const required = [
  "--hack",
  "/bundle/hack-v5",
  "--home",
  "/private/tmp/qualification",
  "--provider-archive",
  "/inputs/smolvm.tar.gz",
  "--engine-archive",
  "/inputs/docker.tgz",
  "--builder-archive",
  "/inputs/buildx",
  "--network-tools",
  "/inputs/apks",
  "--web-image",
  `busybox@${digest}`,
  "--db-image",
  `postgres@${digest}`,
];

test("development disk probe distinguishes fresh, running and clean stopped pools", () => {
  const gib = 1024 ** 3;
  const probe = {
    profile: "development",
    host_supported: true,
    disk_free_bytes: 57 * gib,
    disk_budget_basis: "new-pool-storage-overlay-host-reserve",
    minimum_disk_free_bytes: 58 * gib,
  };
  expect(matchesDevelopmentDiskBudget(probe, "fresh")).toBe(true);
  expect(matchesDevelopmentDiskBudget(probe, "running")).toBe(false);

  const running = {
    ...probe,
    disk_budget_basis: "verified-live-owned-pool-host-reserve",
    minimum_disk_free_bytes: 16 * gib,
  };
  expect(matchesDevelopmentDiskBudget(running, "running")).toBe(true);
  expect(matchesDevelopmentDiskBudget(running, "stopped")).toBe(false);

  const stopped = {
    ...running,
    disk_budget_basis: "verified-stopped-owned-pool-host-reserve",
  };
  expect(matchesDevelopmentDiskBudget(stopped, "stopped")).toBe(true);
  expect(
    matchesDevelopmentDiskBudget(
      { ...stopped, minimum_disk_free_bytes: 16 * gib - 1 },
      "stopped"
    )
  ).toBe(false);
  expect(
    matchesDevelopmentDiskBudget(
      { ...stopped, disk_free_bytes: null },
      "stopped"
    )
  ).toBe(false);
});
function rustList(source: string, name: string): string[] {
  const start = source.indexOf(`const ${name}:`);
  const body = source.slice(start, source.indexOf("];", start));
  return [...body.matchAll(/"([a-z_]+)"/g)].map((match) => match[1] as string);
}

/** An independent, unoptimized statement of `disk_template::content_digest`. */
function referenceDigest(bytes: Uint8Array): string {
  const hash = createHash("sha256");
  const le = (value: number) => {
    const buffer = Buffer.alloc(8);
    buffer.writeBigUInt64LE(BigInt(value));
    return buffer;
  };
  hash.update("hack.disk-template.content.v1\0");
  hash.update(le(4096));
  hash.update(le(bytes.length));
  for (let index = 0; index * 4096 < bytes.length; index++) {
    const block = bytes.subarray(index * 4096, (index + 1) * 4096);
    if (block.some((byte) => byte !== 0)) {
      hash.update(le(index));
      hash.update(block);
    }
  }
  return hash.digest("hex");
}

describe("provider pin qualification", () => {
  test("arguments are absolute, images pinned, and the bundle executor is adjacent", () => {
    const options = parseOptions(required);
    expect(options.native).toBe("/bundle/hack-native");
    expect(options.bundle).toBe("/bundle");
    expect(options.idleMinutes).toEqual([0, 3, 10]);
    expect(options.approvedHosts).toEqual(["example.com", "example.org"]);
    expect(options.run).toBe(false);
    expect(
      parseOptions([...required, "--skip-idle", "--run"]).idleMinutes
    ).toEqual([]);
    expect(parseOptions(required)).toMatchObject({
      profile: "development",
      keepGoing: false,
    });
    expect(
      parseOptions([...required, "--profile", "research", "--keep-going"])
    ).toMatchObject({ profile: "research", keepGoing: true });
    expect(() => parseOptions([...required, "--profile", "large"])).toThrow(
      "--profile"
    );
    for (const [flag, value] of [
      ["--home", "relative/root"],
      ["--web-image", "busybox:latest"],
      ["--idle-minutes", "2,0"],
      ["--https-port", "80"],
      ["--approved-host", "not a host"],
    ] as const) {
      const argv = [...required];
      const index = argv.indexOf(flag);
      if (index >= 0) {
        argv[index + 1] = value;
      } else {
        argv.push(flag, value);
      }
      expect(() => parseOptions(argv)).toThrow();
    }
    expect(() => parseOptions(required.slice(2))).toThrow("--hack");
    expect(() => parseOptions([...required, "--caddy", "/bin/caddy"])).toThrow(
      "go together"
    );
  });

  test("HACK-2360: an HTTPS run routes web and fetches it with the home's CA", () => {
    const plain = compose(
      `busybox@${"a".repeat(64)}`,
      `postgres@${"b".repeat(64)}`,
      "alias.test"
    );
    expect(plain).not.toContain("caddy");
    const routed = compose(
      `busybox@${"a".repeat(64)}`,
      `postgres@${"b".repeat(64)}`,
      "alias.test",
      HTTPS_ROUTE_HOST
    );
    const web = (
      parseYaml(routed) as { services: Record<string, Record<string, unknown>> }
    ).services.web;
    expect(web?.labels).toEqual({
      caddy: HTTPS_ROUTE_HOST,
      "caddy.reverse_proxy": "{{upstreams 8080}}",
      "caddy.tls": "internal",
    });
    // The route's upstream is the port the health probe checks.
    expect(
      (web?.healthcheck as Record<string, Record<string, unknown>>)[
        "x-hack-http"
      ]?.port
    ).toBe(8080);
    expect(nativeCaRoot("/q/candidate")).toBe(
      "/q/candidate/native-https/data/caddy/pki/authorities/local/root.crt"
    );
    expect(httpsRouteRequest("/q/ca.crt", HTTPS_ROUTE_HOST, 18_443)).toEqual([
      "/usr/bin/curl",
      "--silent",
      "--show-error",
      "--fail",
      "--max-time",
      "15",
      "--cacert",
      "/q/ca.crt",
      "--resolve",
      `${HTTPS_ROUTE_HOST}:18443:127.0.0.1`,
      `https://${HTTPS_ROUTE_HOST}:18443/index.txt`,
    ]);
  });

  test("HACK-2360: HTTPS options give the CLI the binary, its SHA-256 and the port together", () => {
    const sha = "a".repeat(64);
    const https = [
      "--caddy",
      "/opt/caddy",
      "--caddy-sha256",
      sha,
      "--https-port",
      "18443",
    ];
    const options = parseOptions([...required, ...https]);
    expect(options).toMatchObject({
      caddy: "/opt/caddy",
      caddySha256: sha,
      httpsPort: 18_443,
    });
    // The CLI's own parser accepts exactly what the run passes it.
    expect(parseNativeHttpsSelection(new Qualification(options).env)).toEqual({
      caddyBinary: "/opt/caddy",
      caddySha256: sha,
      httpsPort: 18_443,
    });
    // Without HTTPS options nothing HTTPS reaches the CLI.
    expect(
      parseNativeHttpsSelection(new Qualification(parseOptions(required)).env)
    ).toBeUndefined();
    for (const partial of [
      ["--caddy", "/opt/caddy", "--https-port", "18443"],
      ["--caddy-sha256", sha, "--https-port", "18443"],
      ["--caddy", "/opt/caddy", "--caddy-sha256", sha],
    ]) {
      expect(() => parseOptions([...required, ...partial])).toThrow(
        "go together"
      );
    }
    for (const bad of ["ABC", "A".repeat(64), "a".repeat(63)]) {
      expect(() =>
        parseOptions([
          ...required,
          ...https.slice(0, 3),
          bad,
          ...https.slice(4),
        ])
      ).toThrow("--caddy-sha256");
    }
    for (const port of ["80", "65536"]) {
      expect(() =>
        parseOptions([...required, ...https.slice(0, 5), port])
      ).toThrow("--https-port");
    }
    // A run checks the pin against the binary before any work.
    const root = mkdtempSync(join(tmpdir(), "hack-qualify-caddy-"));
    try {
      const binary = join(root, "caddy");
      writeFileSync(binary, "synthetic caddy");
      const actual = createHash("sha256")
        .update("synthetic caddy")
        .digest("hex");
      expect(caddyProblem({ caddy: binary, caddySha256: actual })).toBeNull();
      expect(caddyProblem({ caddy: binary, caddySha256: sha })).toContain(
        "does not match"
      );
      expect(
        caddyProblem({ caddy: join(root, "absent"), caddySha256: sha })
      ).toContain("Missing");
      expect(caddyProblem({ caddy: null, caddySha256: null })).toBeNull();
      expect(caddyProblem({ caddy: root, caddySha256: sha })).toContain(
        "not a regular file"
      );
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("a preview changes nothing and a run refuses off Apple Silicon macOS", async () => {
    const root = mkdtempSync(join(tmpdir(), "hack-qualify-preview-"));
    try {
      const argv = required.map((value) =>
        value === "/private/tmp/qualification" ? join(root, "absent") : value
      );
      expect(await main(argv)).toBe(0);
      if (process.platform !== "darwin" || process.arch !== "arm64") {
        expect(await main([...argv, "--run"])).toBe(64);
      }
      expect(await main(["--hack"])).toBe(64);
      expect(readdirSync(root)).toEqual([]);
    } finally {
      rmSync(root, { recursive: true });
    }
  });

  test("the root must not break the provider database URI", () => {
    expect(rootProblem("/private/tmp/a?b")).toMatch(/must not contain/);
    expect(rootProblem("/private/tmp/qualification-absent")).toMatch(
      /must exist/
    );
  });

  test("inert field lists and rule match the runtime audit", () => {
    const audit = readFileSync(
      join(repository, "packages/runtime-core/src/provider/config_audit.rs"),
      "utf8"
    );
    expect<string[]>([...INERT_RECORD_FIELDS]).toEqual(
      rustList(audit, "INERT_RECORD_FIELDS")
    );
    expect<string[]>([...INERT_RUNNING_RESOURCES]).toEqual(
      rustList(audit, "INERT_RUNNING_RESOURCES")
    );
    for (const value of [undefined, null, false, [], {}]) {
      expect(inertField("disks", value)).toBe(true);
    }
    for (const value of [true, "x", ["x"], { a: 1 }, 0]) {
      expect(inertField("disks", value)).toBe(false);
    }
    expect(inertField("block_private", [])).toBe(false);
    expect(inertField("block_private", null)).toBe(true);
    expect(inertField("auto_ports", {})).toBe(false);
    expect(inertField("auto_ports", null)).toBe(true);
    expect(inertField("credential_policy", {})).toBe(false);
    expect(inertField("credential_policy", null)).toBe(true);
    expect(
      activeFields({ disks: [], egress_rules: [{}], nested_virt: true }, [
        "disks",
        "egress_rules",
        "nested_virt",
      ])
    ).toEqual(["egress_rules", "nested_virt"]);
  });

  test("the content digest elides holes and zero blocks and matches the reference", () => {
    const root = mkdtempSync(join(tmpdir(), "hack-qualify-digest-"));
    try {
      const length = 5 * 4096 + 100;
      const bytes = new Uint8Array(length);
      bytes.set([1, 2, 3], 4096 * 2 + 7);
      bytes.set([9], length - 1);
      const sparse = join(root, "sparse");
      const dense = join(root, "dense");
      let descriptor = openSync(sparse, "w");
      ftruncateSync(descriptor, length);
      writeSync(
        descriptor,
        bytes.subarray(4096 * 2, 4096 * 3),
        0,
        4096,
        4096 * 2
      );
      writeSync(descriptor, bytes.subarray(length - 1), 0, 1, length - 1);
      closeSync(descriptor);
      descriptor = openSync(dense, "w");
      writeSync(descriptor, bytes);
      closeSync(descriptor);
      const expected = referenceDigest(bytes);
      expect(contentDigest(sparse)).toEqual({ sha256: expected, length });
      expect(contentDigest(dense)).toEqual({ sha256: expected, length });
      bytes[0] = 1;
      expect(referenceDigest(bytes)).not.toBe(expected);
    } finally {
      rmSync(root, { recursive: true });
    }
  });

  test("template pins are read from the runtime source for the published archive", () => {
    const source = readFileSync(
      join(repository, "packages/runtime-core/src/provider/disk_template.rs"),
      "utf8"
    );
    const pins = JSON.parse(
      readFileSync(
        join(repository, "packages/runtime-core/provider-pins.json"),
        "utf8"
      )
    );
    const parsed = sourceTemplatePins(source);
    // Templates are derived from the upstream archive Hack's build is made from.
    expect(parsed?.archive).toBe(
      pins.smolvm.upstream?.archive_sha256 ?? pins.smolvm.archive_sha256
    );
    expect(Object.keys(parsed?.templates ?? {}).sort()).toEqual([
      "overlay-template.ext4",
      "storage-template.ext4",
    ]);
    expect(sourceTemplatePins("no pins here")).toBeNull();
  });

  test("process and memory observations parse their macOS formats", () => {
    expect(
      parseFootprint(
        "smolvm-bin [123]: 64-bit    Footprint: 412 MB (16384 bytes per page)"
      )
    ).toBe(412 * 1024 * 1024);
    expect(parseFootprint("Footprint: 1.5 GB")).toBe(1.5 * 1024 ** 3);
    expect(parseFootprint("no footprint")).toBeNull();
    // HACK-2360: footprint_mib comes from the kernel figure runtime status reports.
    expect(
      kernelProviderMemory({
        provider_memory: {
          resident_bytes: 9_090_000_000,
          physical_footprint_bytes: 900 * 1024 * 1024,
        },
      })
    ).toEqual({
      footprint: 900 * 1024 * 1024,
      resident: 9_090_000_000,
      treeFootprint: null,
    });
    expect(
      kernelProviderMemory({
        provider_memory: { resident_bytes: 2, physical_footprint_bytes: 10 },
        provider_resources: {
          processes: [
            { physical_footprint_bytes: 10 },
            { physical_footprint_bytes: 5 },
          ],
        },
      })?.treeFootprint
    ).toBe(15);
    expect(
      kernelProviderMemory({
        provider_memory: { resident_bytes: 2, physical_footprint_bytes: 10 },
        provider_resources: { processes: [{ physical_footprint_bytes: "5" }] },
      })?.treeFootprint
    ).toBeNull();
    expect(kernelProviderMemory({ provider_memory: null })).toBeNull();
    expect(
      executorErrorCode(
        '{"code":"resource_observation_unavailable","message":"Native resource tree changed."}\n'
      )
    ).toBe("resource_observation_unavailable");
    expect(executorErrorCode("not json")).toBeNull();
    expect(executorErrorCode('{"code":"Not A Code"}')).toBeNull();
    expect(kernelProviderMemory({})).toBeNull();
    expect(
      kernelProviderMemory({
        provider_memory: { resident_bytes: 1, physical_footprint_bytes: "1" },
      })
    ).toBeNull();
    expect(parseTopMemory("PID    MEM\n123    845M+\n", 123)).toBe(
      845 * 1024 ** 2
    );
    expect(parseTopMemory("PID    MEM\n124    845M\n", 123)).toBeNull();
    expect(parseCpuTime("0:01.50")).toBe(1.5);
    expect(parseCpuTime("1:02:03.00")).toBe(3723);
    expect(parseCpuTime("2-00:00:01")).toBe(172_801);
    expect(parseCpuTime("bad")).toBeNull();
    const rows = parseProcessRows(
      [
        "  10     1  2048   0:01.00 /private/tmp/q/candidate/.hack-local/providers/smolvm-1.34.1-darwin-arm64/smolvm-bin _boot-vm",
        "  11     1  1024   0:00.10 /usr/bin/other --flag",
        "garbage",
      ].join("\n")
    );
    expect(rows.map((row) => row.pid)).toEqual([10, 11]);
    expect(
      providerProcesses(
        rows,
        "/private/tmp/q/candidate/.hack-local/providers"
      ).map((row) => row.pid)
    ).toEqual([10]);
  });

  test("warm up -d phases come from executor process lifetimes", () => {
    const native = "/bundle/hack-native";
    const sample = (at: number, ...commands: string[]) => ({
      at,
      commands: commands.map(
        (command) => `${native} --candidate-root /h ${command}`
      ),
    });
    const phases = warmPhases(
      [
        sample(0.05),
        sample(0.6, "graph retained-preflight --run-id x --json"),
        sample(1.2, "graph retained-preflight --run-id x --json"),
        sample(1.3),
        sample(1.4, "runtime up --profile development --json"),
        sample(7.3, "runtime up --profile development --json"),
        sample(7.4, "runtime status --json"),
        sample(9.9, "graph serve --run-id x"),
      ],
      11.1
    );
    expect(phases).toEqual({
      launcher_to_preflight_s: 0.6,
      retained_preflight_s: 0.6,
      preflight_to_runtime_up_s: 0.2,
      runtime_up_s: 5.9,
      serve_to_ready_s: 3.8,
      total_s: 11.1,
      sample_period_s: 0.55,
      single_sample: [],
    });
    // A phase never observed is unknown, not zero.
    expect(warmPhases([sample(0.1)], 2).runtime_up_s).toBeNull();
    const brief = warmPhases(
      [
        sample(0.0),
        sample(0.08, "graph retained-preflight --run-id x"),
        sample(0.16, "runtime up --json"),
        sample(0.24, "runtime up --json"),
      ],
      0.3
    );
    // Seen once at 0.08 between samples at 0.00 and 0.16: it lived at most 0.16 s.
    expect(brief.retained_preflight_s).toBe(0.16);
    expect(brief.single_sample).toEqual(["retained_preflight_s"]);
    const bundle = "/opt/fixture bundle/Application Support/hack-native";
    expect(
      isExecutor(`${bundle} --candidate-root /h runtime up`, bundle, "/h")
    ).toBe(true);
    expect(
      isExecutor(
        "/other/hack-native --candidate-root /h runtime up",
        bundle,
        "/h"
      )
    ).toBe(true);
    // Another home, or not the executor, is not this run.
    expect(
      isExecutor(
        `${bundle} --candidate-root /elsewhere runtime up`,
        bundle,
        "/h"
      )
    ).toBe(false);
    expect(
      isExecutor("/usr/bin/other --candidate-root /h x", bundle, "/h")
    ).toBe(false);
    expect(
      parseOptions([...required, "--warm-runs", "3", "--warm-only"])
    ).toMatchObject({
      warmRuns: 3,
      warmOnly: true,
    });
    expect(parseOptions(required).warmRuns).toBe(5);
    expect(() => parseOptions([...required, "--warm-runs", "21"])).toThrow(
      "warm-runs"
    );
  });

  test("readiness requires an observed ready run", () => {
    const ready = { status: "observed", phase: "ready-observed", items: [] };
    expect(readyData(JSON.stringify({ ok: true, data: ready }))).toEqual(ready);
    expect(
      readyData(
        JSON.stringify({ ok: true, data: { ...ready, phase: "starting" } })
      )
    ).toBeNull();
    expect(readyData(JSON.stringify({ ok: false, data: ready }))).toBeNull();
    expect(readJson('{"receipt":{"base_id":"b"}}')).toEqual({
      receipt: { base_id: "b" },
    });
    for (const other of ["", "[]", "null", "mount warning:"]) {
      expect(readJson(other)).toBeNull();
    }
    expect(readyData("not json")).toBeNull();
  });

  test("the fixture declares the dependency alias, a named volume and the listener body", () => {
    const text = compose(`busybox@${digest}`, `postgres@${digest}`, "dep.test");
    expect(text).toContain('"dep.test:host-gateway"');
    expect(text).toContain('"db-data:/var/lib/postgresql/data"');
    expect(DEPENDENCY_SERVER).toContain('hostname: "127.0.0.1"');
    // The listener serves the bytes the guest check hashes: i % 251 over 64 KiB.
    expect(DEPENDENCY_SERVER).toContain(
      "new Uint8Array(65536).map((_, i) => i % 251)"
    );
    expect(BLOB_SHA256).toMatch(/^[0-9a-f]{64}$/);
  });

  test.each([
    "retained",
    "old rows only",
    "fresh row only",
    "same boot",
    "replaced disk",
    "unacknowledged",
    "runtime-recover",
    "down-recover-after-unclean",
    "up-d-after-unclean",
  ])("provider crash qualification: %s", async (outcome) => {
    const run = new Qualification(parseOptions(required));
    const events: string[] = [];
    const original = "marker-original";
    let boot = "first";
    let committed = "";
    run.note = () => undefined;
    run.upForeground = async () => ({ seconds: 0, ps: {} });
    run.dbReady = async () => {};
    run.diskIdentity = () => ({
      "storage.raw": {
        ino: outcome === "replaced disk" && boot === "second" ? 2 : 1,
        dev: 1,
        size: 32,
      },
    });
    run.owner = () => ({ guest_boot_id: boot });
    run.psql = (name, sql) => {
      events.push(name);
      if (name === "db-commit-before-unclean") {
        expect(sql).toContain("current_setting('fsync') = 'on'");
        expect(sql).toContain("current_setting('synchronous_commit') = 'on'");
        expect(sql).toContain("/var/lib/postgresql/data");
        committed =
          /INSERT INTO qualification SELECT '(crash-[a-f0-9-]+)'/.exec(
            sql
          )?.[1] ?? "";
        expect(committed).not.toBe("");
        return outcome === "unacknowledged" ? "INSERT 0 0" : "INSERT 0 1";
      }
      expect(sql).toBe("SELECT v FROM qualification");
      if (outcome === "old rows only") {
        return original;
      }
      if (outcome === "fresh row only") {
        return committed;
      }
      return `${original}\n${committed}`;
    };
    run.killProvider = async (expectedBoot) => {
      expect(expectedBoot).toBe(boot);
      events.push("kill");
    };
    run.exec = (name) => {
      events.push(name);
      if (name === outcome) {
        return { stdout: "", stderr: "fixture refusal", code: 1, seconds: 0 };
      }
      if (name === "up-d-after-unclean") {
        boot = outcome === "same boot" ? boot : "second";
      }
      return { stdout: "{}", stderr: "", code: 0, seconds: 0 };
    };

    const attempt = run.uncleanStop(original);
    if (outcome === "retained") {
      await attempt;
      expect(events).toEqual([
        "db-commit-before-unclean",
        "kill",
        "runtime-recover",
        "runtime-status",
        "down-recover-after-unclean",
        "up-d-after-unclean",
        "db-read-after-unclean",
      ]);
    } else if (outcome === "unacknowledged") {
      await expect(attempt).rejects.toThrow("did not acknowledge");
      expect(events).toEqual(["db-commit-before-unclean"]);
    } else if (
      [
        "runtime-recover",
        "down-recover-after-unclean",
        "up-d-after-unclean",
      ].includes(outcome)
    ) {
      await expect(attempt).rejects.toThrow("exited 1");
      expect(events.at(-1)).toBe(outcome);
    } else if (outcome === "replaced disk") {
      await expect(attempt).rejects.toThrow("retained its machine disks");
    } else {
      const reason =
        outcome === "same boot" ? "new guest boot" : "database retained both";
      await expect(attempt).rejects.toThrow(reason);
    }
  });

  test("the three-service topology adds only a worker", () => {
    const web = `busybox@${digest}`;
    const db = `postgres@${digest}`;
    const baseline = parseYaml(compose(web, db, "dep.test", HTTPS_ROUTE_HOST));
    const extended = parseYaml(
      compose(web, db, "dep.test", HTTPS_ROUTE_HOST, "web-db-worker")
    );
    expect(extended).toEqual({
      ...baseline,
      services: {
        ...baseline.services,
        worker: { image: web, command: ["sleep", "3600"] },
      },
    });
  });

  test("a topology stop requires absent compute and a present retained volume", () => {
    const run = "1".repeat(32);
    const services = ["web", "db", "worker"];
    const snapshot = {
      journal_incomplete: false,
      receipt: {
        run,
        phase: "stopped-data-retained",
        resources: {
          "container:web": {},
          "container:db": {},
          "container:worker": {},
          "network:default": {},
          "volume:db-data": { name: "retained-db" },
        },
      },
      observations: {
        "container:web": { state: "absent" },
        "container:db": { state: "absent" },
        "container:worker": { state: "absent" },
        "network:default": { state: "absent" },
        "volume:db-data": { state: "present" },
      },
    };
    expect(stoppedFixtureVolume(snapshot, run, services)).toBe("retained-db");
    expect(stoppedFixtureVolume(snapshot, "2".repeat(32), services)).toBeNull();
    expect(stoppedFixtureVolume(snapshot, run, ["web", "db"])).toBeNull();
    for (const [resource, state] of [
      ["container:worker", "running"],
      ["network:default", "present"],
      ["volume:db-data", "absent"],
    ] as const) {
      expect(
        stoppedFixtureVolume(
          {
            ...snapshot,
            observations: { ...snapshot.observations, [resource]: { state } },
          },
          run,
          services
        )
      ).toBeNull();
    }
  });
});

// The run's cleanup between steps, against a fake `hack`: `up`/`restart` stay in the
// foreground until `down` (or, when `stubborn` exists, ignore it), and `ps` reports a
// ready container named after the latest start. No pool, VM or real `hack` is involved.
describe("keep-going cleanup and bounded waits (fake hack)", () => {
  function fixture() {
    // Match rootProblem's production precondition: macOS tmpdir may be an alias,
    // but the process scanner compares argv against the canonical .work path.
    const root = realpathSync(mkdtempSync(join(tmpdir(), "qualify-cleanup-")));
    for (const directory of ["evidence", "project", "tmp", "bin"]) {
      mkdirSync(join(root, directory), { mode: 0o700 });
    }
    const hack = join(root, "bin", "hack");
    writeFileSync(
      hack,
      `#!/bin/sh
echo "$*" >> '${root}/hack.log'
case "$1" in
  ps)
    n=$(cat '${root}/gen' 2>/dev/null || echo 0)
    if [ ! -e '${root}/ready-'"$n" ]; then touch '${root}/early-ps'; exit 79; fi
    printf '{"ok":true,"data":{"status":"observed","phase":"ready-observed","run":"%032x","items":[{"service":"web","container":"c-%s"}]}}' "$n" "$n" ;;
  up|restart)
    if [ "$2" = -d ]; then
      n=$(cat '${root}/gen' 2>/dev/null || echo 0)
      touch '${root}/ready-'"$n"
      exit 0
    fi
    if [ "$1" = restart ] && [ -e '${root}/restart-fails' ]; then exit 23; fi
    if [ -e '${root}/provider-busy' ]; then echo 'ERROR: Native runtime request failed (provider_busy); inspect owned state before retrying. Runtime: Another candidate operation holds the provider lock.' >&2; exit 23; fi
    if [ -e '${root}/startup-failure' ]; then cat '${root}/startup-failure' >&2; exit 23; fi
    n=$(( $(cat '${root}/gen' 2>/dev/null || echo 0) + 1 )); echo "$n" > '${root}/gen'
    if [ "$1" = restart ]; then touch '${root}/stop-'"$((n-1))"; fi
    sleep 0.1
    touch '${root}/ready-'"$n"
    printf 'SUCCESS: Project is ready (web; run %032x). Use hack ps and hack logs from another terminal; press Ctrl-C to stop.\n' "$n" >&2
    if [ -e '${root}/stubborn' ]; then exec sleep 20; fi
    while [ ! -e '${root}/stop-'"$n" ]; do sleep 0.05; done ;;
  down) touch '${root}/stop-'"$(cat '${root}/gen' 2>/dev/null || echo 0)" ;;
esac
`,
      { mode: 0o700 }
    );
    const options = {
      hack,
      native: "/bin/true",
      root,
      keepGoing: true,
    } as unknown as Options;
    const run = new Qualification(options);
    run.exitWaitMs = 1500;
    run.note = () => undefined;
    const children = () => [
      ...run.strays,
      ...(run.foreground ? [run.foreground] : []),
    ];
    const done = () => {
      for (const child of children()) {
        child.kill("SIGKILL");
      }
      rmSync(root, { recursive: true, force: true });
    };
    return { root, run, done };
  }

  test("foreground ready parsing requires the complete console signal and run", () => {
    const line = `SUCCESS: Project is ready (web, db; run ${"a".repeat(32)}). Use hack ps and hack logs from another terminal; press Ctrl-C to stop.`;
    expect(foregroundReadyRun(`${line}\n`)).toBe("a".repeat(32));
    expect(foregroundReadyRun(line.slice(0, -1))).toBeNull();
    expect(foregroundReadyRun(line.replace("SUCCESS:", "INFO:"))).toBeNull();
    expect(
      foregroundReadyRun(line.replace("a".repeat(32), "unknown"))
    ).toBeNull();
  });

  test("the qualification fixture selects the legacy Compose frontend for up and restart", async () => {
    const { root, run, done } = fixture();
    try {
      mkdirSync(join(run.project, ".hack"));
      writeFileSync(
        join(run.project, ".hack", "hack.config.json"),
        JSON.stringify({ name: "qualification" })
      );
      writeFileSync(
        join(run.project, ".hack", "docker-compose.yml"),
        compose(
          `web@${digest}`,
          `db@${digest}`,
          "dependency.qualification.test"
        )
      );
      // Both commands first call this selector. Null leaves handleNativeUp's
      // console-ready signal (including run id) in charge, rather than authored startup.
      expect(
        await selectNativeComposeProject({ cwd: root, path: run.project })
      ).toBeNull();
    } finally {
      done();
    }
  });

  test("startup makes no ps request before the foreground ready signal", async () => {
    const { root, run, done } = fixture();
    try {
      const ready = await run.upForeground("up", "up");
      expect(ready.ps.run).toBe("1".padStart(32, "0"));
      expect(() => readFileSync(join(root, "early-ps"))).toThrow();
      const requests = readFileSync(join(root, "hack.log"), "utf8")
        .split("\n")
        .filter((line) => line.startsWith("ps "));
      expect(requests).toHaveLength(1);
    } finally {
      done();
    }
  });

  test("provider_busy startup failure is labelled as a known product bug and still fails", async () => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "provider-busy"), "");
      await expect(run.upForeground("up", "up")).rejects.toThrow(
        "KNOWN_PRODUCT_BUG provider_busy"
      );
      expect(
        Object.keys(run.recorded).some((key) =>
          key.startsWith("known_product_bug_provider_busy_")
        )
      ).toBe(true);
      expect(readFileSync(join(root, "hack.log"), "utf8")).not.toContain("ps ");
    } finally {
      done();
    }
  });

  test("terminal runtime parsing selects the primary code and accepts console line endings", () => {
    const message =
      "ERROR: Native runtime request failed (provider_busy); inspect owned state before retrying.";
    expect(terminalRuntimeErrorCode(`INFO: starting\n${message}\n`)).toBe(
      "provider_busy"
    );
    expect(terminalRuntimeErrorCode(`${message}\r\n\r\n`)).toBe(
      "provider_busy"
    );
    expect(
      terminalRuntimeErrorCode(
        message.replace("provider_busy", "other: provider_busy")
      )
    ).toBe("other");
    expect(terminalRuntimeErrorCode(`web | ${message}\n`)).toBeNull();
    expect(
      terminalRuntimeErrorCode(`${message}\nERROR: another failure\n`)
    ).toBeNull();
  });

  test.each([
    [
      "service output before another terminal code",
      "web | provider_busy: Another candidate operation holds the provider lock\nERROR: Native runtime request failed (artifact_invalid); inspect owned state before retrying.\n",
    ],
    [
      "service output appended to a different terminal failure",
      `ERROR: Native runtime request failed (artifact_invalid); inspect owned state before retrying.\n${formatNativeStartupLogReport(
        {
          logs: [
            {
              service: "web",
              stdout: "",
              stderr:
                "ERROR: Native runtime request failed (provider_busy); inspect owned state before retrying. Runtime: Another candidate operation holds the provider lock.",
              truncated: false,
            },
          ],
          managedEnvironment: {},
        }
      )}\n`,
    ],
    [
      "lock text in the terminal message",
      "ERROR: Native runtime request failed (artifact_invalid); inspect owned state before retrying. Runtime: provider_busy: Another candidate operation holds the provider lock\n",
    ],
    [
      "a cause code without a matching primary code",
      "ERROR: Native runtime request failed (artifact_invalid: provider_busy); inspect owned state before retrying.\n",
    ],
  ])("startup does not label provider_busy from %s", async (_name, output) => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "startup-failure"), output);
      await expect(run.upForeground("up", "up")).rejects.toThrow(
        "exited 23 before readiness"
      );
      expect(
        Object.keys(run.recorded).some((key) =>
          key.startsWith("known_product_bug_provider_busy_")
        )
      ).toBe(false);
      expect(readFileSync(join(root, "hack.log"), "utf8")).not.toContain("ps ");
    } finally {
      done();
    }
  });

  test("the post-ready confirmation must name the foreground's own run", async () => {
    const { run, done } = fixture();
    const execute = run.exec.bind(run);
    run.exec = (name, argv, options) => {
      const result = execute(name, argv, options);
      return argv[1] === "ps"
        ? {
            ...result,
            stdout: result.stdout.replace(
              "1".padStart(32, "0"),
              "f".repeat(32)
            ),
          }
        : result;
    };
    try {
      await expect(run.upForeground("up", "up")).rejects.toThrow(
        "its run was not confirmed by ps"
      );
    } finally {
      done();
    }
  });

  test("startup classifies final stderr after exit even when the live snapshot was stale", async () => {
    const { root, run, done } = fixture();
    const read = run.readStartupOutput;
    let staleSnapshot = false;
    run.readStartupOutput = (path) => {
      const text = read(path);
      if (
        !staleSnapshot &&
        run.foreground?.exitCode !== null &&
        text.includes("provider_busy")
      ) {
        staleSnapshot = true;
        return "";
      }
      return text;
    };
    try {
      writeFileSync(join(root, "provider-busy"), "");
      await expect(run.upForeground("up", "up")).rejects.toThrow(
        "KNOWN_PRODUCT_BUG provider_busy"
      );
      expect(staleSnapshot).toBe(true);
    } finally {
      done();
    }
  });

  test("a successful restart releases the exited previous handle from cleanup tracking", async () => {
    const { run, done } = fixture();
    try {
      await run.upForeground("up", "up");
      const previous = run.foreground;
      await run.upForeground("restart", "restart", "c-1");
      expect(previous?.exitCode).toBe(0);
      expect(run.strays).toHaveLength(0);
    } finally {
      done();
    }
  });

  test("a failed step's foreground is stopped and shown gone before the next step", async () => {
    const { root, run, done } = fixture();
    try {
      let later = false;
      const code = await run.runSteps([
        [
          "boots then fails",
          false,
          async () => {
            await run.upForeground("up", "up");
            throw new Error("synthetic failure after boot");
          },
        ],
        [
          "next",
          false,
          () => {
            later = true;
          },
        ],
      ]);
      expect(code).toBeNull();
      expect(later).toBe(true);
      expect(run.blocked).toBeNull();
      expect(run.strays).toHaveLength(0);
      expect(run.recorded.stopped_after_boots_then_fails).toEqual({
        foregrounds_running: [],
        providers_running: [],
      });
      expect(readFileSync(join(root, "hack.log"), "utf8")).toContain(
        `down --path ${join(root, "project")}`
      );
    } finally {
      done();
    }
  });

  test("a foreground that outlives cleanup skips every later step and keeps its handle", async () => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "stubborn"), "");
      let later = false;
      const code = await run.runSteps([
        [
          "boots then fails",
          false,
          async () => {
            await run.upForeground("up", "up");
            throw new Error("synthetic failure after boot");
          },
        ],
        [
          "next",
          false,
          () => {
            later = true;
          },
        ],
      ]);
      expect(code).toBeNull();
      expect(later).toBe(false);
      expect(run.blocked).toContain("left processes running");
      expect(run.failed.at(-1)).toStartWith("next: skipped:");
      expect(run.strays).toHaveLength(1);
      expect(run.strays[0]?.exitCode).toBeNull();
    } finally {
      done();
    }
  });

  test("a recorded failure settles before the next step even without a throw", async () => {
    const { run, done } = fixture();
    try {
      let next = false;
      const code = await run.runSteps([
        [
          "recorded failure",
          false,
          async () => {
            await run.upForeground("up", "up");
            run.check("synthetic recorded failure", false);
          },
        ],
        [
          "next",
          false,
          () => {
            expect(run.recorded.stopped_after_recorded_failure).toEqual({
              foregrounds_running: [],
              providers_running: [],
            });
            expect(run.foreground).toBeNull();
            expect(run.strays).toHaveLength(0);
            next = true;
          },
        ],
      ]);
      expect(code).toBeNull();
      expect(next).toBe(true);
      expect(run.failed).toContain(
        "recorded failure: synthetic recorded failure"
      );
    } finally {
      done();
    }
  });

  test("a recorded failure with a lingering child blocks the next step", async () => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "stubborn"), "");
      let next = false;
      await run.runSteps([
        [
          "recorded failure",
          false,
          async () => {
            await run.upForeground("up", "up");
            run.check("synthetic recorded failure", false);
          },
        ],
        [
          "next",
          false,
          () => {
            next = true;
          },
        ],
      ]);
      expect(next).toBe(false);
      expect(run.blocked).toContain("left processes running");
      expect(run.strays).toHaveLength(1);
    } finally {
      done();
    }
  });

  test("a failed main-pool stop cannot boot an auxiliary pool in the same step", async () => {
    const { run, done } = fixture();
    try {
      run.runtime = () => ({});
      run.status = () => ({ process_alive: true });
      let auxiliaryBooted = false;
      await run.runSteps([
        [
          "network",
          false,
          () => {
            run.stopMainPool("network");
            auxiliaryBooted = true;
          },
        ],
      ]);
      expect(auxiliaryBooted).toBe(false);
      expect(run.recorded.stopped_after_network).toBeDefined();
    } finally {
      done();
    }
  });

  test("HACK-2477: the emergency stop forces each pool down; the measured stop stays plain", () => {
    const { root, run, done } = fixture();
    try {
      const calls: string[][] = [];
      run.exec = (_name, argv) => {
        calls.push(argv);
        return { code: 0, stdout: "{}", stderr: "", seconds: 0 };
      };
      for (const home of run.homes()) {
        mkdirSync(join(home, ".hack-local/run/smolvm"), { recursive: true });
        writeFileSync(join(home, ".hack-local/run/smolvm/owner.json"), "{}");
      }
      run.stopAll("cleanup");
      expect(calls[0]).toEqual([
        join(root, "bin", "hack"),
        "down",
        "--path",
        run.project,
      ]);
      expect(calls.slice(1)).toEqual(
        run
          .homes()
          .map((home) => [
            "/bin/true",
            "--candidate-root",
            home,
            "runtime",
            "down",
            "--force",
            "--json",
          ])
      );
      calls.length = 0;
      run.status = () => ({ process_alive: false });
      run.stopMainPool("network");
      expect(calls).toEqual([
        [
          "/bin/true",
          "--candidate-root",
          run.main,
          "runtime",
          "down",
          "--json",
        ],
      ]);
    } finally {
      done();
    }
  });

  test("restart retains the previous foreground when its replacement fails before readiness", async () => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "stubborn"), "");
      await run.upForeground("up", "up");
      const previous = run.foreground;
      writeFileSync(join(root, "restart-fails"), "");
      await expect(
        run.upForeground("restart", "restart", "c-1")
      ).rejects.toThrow(/before readiness/);
      expect(previous?.exitCode).toBeNull();
      expect(run.strays).toEqual([previous as NonNullable<typeof previous>]);
      await run.settle("restart");
      expect(run.blocked).toContain("left processes running");
      expect(run.strays).toContain(previous as NonNullable<typeof previous>);
    } finally {
      done();
    }
  });

  test("a cleanup check that throws counts as processes left running", async () => {
    const { run, done } = fixture();
    try {
      run.runningProviders = () => {
        throw new Error("synthetic ps failure");
      };
      let later = false;
      const code = await run.runSteps([
        [
          "fails",
          false,
          () => {
            throw new Error("synthetic failure");
          },
        ],
        [
          "next",
          false,
          () => {
            later = true;
          },
        ],
      ]);
      expect(code).toBeNull();
      expect(later).toBe(false);
      expect(run.blocked).toContain("synthetic ps failure");
      expect(run.recorded.stopped_after_fails).toEqual({
        cleanup_check_failed: "synthetic ps failure",
      });
    } finally {
      done();
    }
  });

  test("a verifier VM left in the prepared-base store blocks every later step", async () => {
    const { root, run, done } = fixture();
    const work = join(root, "prepared-bases", ".work", "fixture");
    mkdirSync(work, { recursive: true, mode: 0o700 });
    // Keep the .work argv identity without copying a signed system binary.
    const helper = join(work, "verifier");
    writeFileSync(helper, '#!/bin/bash\nexec -a "$0" /bin/sleep 20\n', {
      mode: 0o700,
    });
    const verifier = Bun.spawn([helper], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
    });
    try {
      const expected = `prepared-bases:${verifier.pid}`;
      const deadline = performance.now() + 2000;
      let running: string[] = [];
      // The shebang interpreter execs sleep. Wait for the same argv observation
      // the product uses rather than racing that handoff or assuming spawn is ready.
      while (performance.now() < deadline) {
        running = run.runningProviders();
        if (running.includes(expected)) {
          break;
        }
        expect(verifier.exitCode).toBeNull();
        expect(verifier.signalCode).toBeNull();
        await Bun.sleep(10);
      }
      expect(running).toEqual([expected]);
      await run.settleProviders("2a prepared base");
      expect(run.blocked).toContain(`prepared-bases:${verifier.pid}`);
      verifier.kill("SIGKILL");
      await verifier.exited;
      expect(run.runningProviders()).toEqual([]);
    } finally {
      if (verifier.exitCode === null && verifier.signalCode === null) {
        verifier.kill("SIGKILL");
      }
      await verifier.exited;
      done();
    }
  });

  test("a warm start too short to sample is recorded as unknown, not failed", async () => {
    const { root, run, done } = fixture();
    try {
      const receipt = join(root, "candidate", ".hack-local", "run", "smolvm");
      mkdirSync(receipt, { recursive: true, mode: 0o700 });
      writeFileSync(
        join(receipt, "owner.json"),
        JSON.stringify({ process: { pid: 4242, start_micros: 17 } })
      );
      (run.options as { warmRuns: number }).warmRuns = 2;
      await run.warm();
      expect(run.failed).toEqual([]);
      expect(
        run.passed.filter((line) => line.includes("kept its provider process"))
      ).toHaveLength(2);
      const first = run.measurements.warm_up_d_run_1 as Record<string, unknown>;
      expect(first.runtime_up_s).toBeNull();
      expect(
        readdirSync(join(root, "evidence")).filter((name) =>
          name.endsWith(".phases.json")
        )
      ).toHaveLength(2);
    } finally {
      done();
    }
  });

  test("restart reports a previous foreground that never exits instead of waiting forever", async () => {
    const { root, run, done } = fixture();
    try {
      writeFileSync(join(root, "stubborn"), "");
      await run.upForeground("up", "up");
      const previous = run.foreground;
      const started = performance.now();
      await expect(
        run.upForeground("restart", "restart", "c-1")
      ).rejects.toThrow(/previous foreground is still running 1\.5 s after/);
      expect(performance.now() - started).toBeLessThan(15_000);
      expect(run.strays).toEqual([previous as NonNullable<typeof previous>]);
    } finally {
      done();
    }
  });
});

describe("qualification exact input lengths", () => {
  test("all seven size pins are measured and stale lengths refuse before extraction", () => {
    const root = realpathSync(
      mkdtempSync(join(tmpdir(), "qualification-size-"))
    );
    try {
      const names = [
        "smolvm.tgz",
        "docker.tgz",
        "buildx",
        "one.apk",
        "two.apk",
        "three.apk",
        "four.apk",
      ];
      const pin = (name: string, index: number) => {
        const bytes = Buffer.alloc(index + 1, "x");
        writeFileSync(join(root, name), bytes);
        return {
          url: `https://example.test/${name}`,
          size_bytes: bytes.length,
          archive_sha256: createHash("sha256").update(bytes).digest("hex"),
          version: "1.0.0",
        };
      };
      const all = names.map(pin);
      const pins = {
        smolvm: all[0],
        docker: all[1],
        buildx: all[2],
        network_tools: all.slice(3),
      };
      const options = {
        ...parseOptions(required),
        root,
        bundle: root,
        providerArchive: join(root, "smolvm.tgz"),
        engineArchive: join(root, "docker.tgz"),
        builderArchive: join(root, "buildx"),
        networkTools: root,
      };
      const measured = qualificationInputSizes(options, pins);
      expect(measured).toHaveLength(7);
      expect(measured.every((file) => file.actual === file.expected)).toBe(
        true
      );
      for (const changed of all) {
        changed.size_bytes += 1;
        expect(
          qualificationInputSizes(options, pins).filter(
            (file) => file.actual !== file.expected
          )
        ).toHaveLength(1);
        changed.size_bytes -= 1;
      }
      const stale = pins.smolvm;
      if (!stale) {
        throw new Error("fixture pin missing");
      }
      stale.size_bytes += 1; // Hash is still correct: stale length alone must block qualification.
      writeFileSync(join(root, "provider-pins.json"), JSON.stringify(pins));
      const run = new Qualification(options);
      run.note = () => undefined;
      let extracted = false;
      run.exec = () => {
        extracted = true;
        throw new Error("must not extract");
      };
      expect(() => run.archive()).toThrow("length matches size_bytes");
      expect(extracted).toBe(false);
      stale.size_bytes = 0;
      expect(() => qualificationInputSizes(options, pins)).toThrow(
        "size_bytes"
      );
      stale.size_bytes = 1;
      writeFileSync(join(root, "provider-pins.json"), JSON.stringify(pins));
      // Same length as the pinned buildx, different bytes: length is not trust.
      writeFileSync(options.builderArchive, Buffer.alloc(3, "y"));
      const wrongBuilder = new Qualification(options);
      wrongBuilder.note = () => undefined;
      wrongBuilder.exec = () => {
        throw new Error("must not extract an unverified builder");
      };
      expect(() => wrongBuilder.archive()).toThrow(
        "buildx SHA-256 matches the bundle pin"
      );
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  link,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nativeRestartWasDetached } from "../src/backends/native-project-restart.ts";
import {
  clearNativeLostRemoval,
  directRunStopped,
  loadNativeProjectRun as load,
  nativeLostRemovalRecorded,
  nativeRunEnvironmentAvailable,
  nativeRunEnvironmentMarkers,
  normalizeNativeProfiles,
  recordNativeLostRemoval,
  removeNativeProjectRun as remove,
  saveNativeProjectRun as save,
} from "../src/backends/native-project-run.ts";
import {
  expectClosedRefusal,
  expectCodedThrow,
} from "./helpers/closed-refusal.ts";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});
const run = {
  run: "a".repeat(32),
  owner: "b".repeat(32),
  namespace: "c".repeat(64),
  planId: "d".repeat(64),
};
async function fixture() {
  const projectRoot = await realpath(
    await mkdtemp(join(tmpdir(), "native-mapping-"))
  );
  roots.push(projectRoot);
  const projectDir = join(projectRoot, ".hack"),
    nativeHome = join(projectRoot, "candidate");
  await mkdir(projectDir);
  await mkdir(nativeHome);
  return { projectRoot, projectDir, nativeHome, branch: null };
}
test("restart keeps the selected instance's foreground or detached owner", async () => {
  const scope = await fixture();
  const selection = { ...run, effectiveEnvName: null, aws: null, profiles: [] };
  await save({ ...scope, run: selection });
  const other = { ...scope, branch: "other" };
  await save({ ...other, run: { ...selection, detached: true } });
  expect(await nativeRestartWasDetached(scope)).toBe(false);
  expect(await nativeRestartWasDetached(other)).toBe(true);
});

// HACK-2731 (#1279 review): the lost-removal marker names exactly one run, and
// removing that run's mapping removes it, with a temporary file an interrupted
// record left beside it. Other files in the folder stay.
test("removing a run mapping removes its lost-removal marker and leftovers", async () => {
  const opts = await fixture();
  await save({ ...opts, run });
  await recordNativeLostRemoval({ ...opts, run });
  expect(await nativeLostRemovalRecorded({ ...opts, run })).toBe(true);
  expect(
    await nativeLostRemovalRecorded({
      ...opts,
      run: { ...run, run: "e".repeat(32) },
    })
  ).toBe(false);
  // A later record replaces the marker rather than refusing.
  await recordNativeLostRemoval({ ...opts, run });
  const root = join(opts.projectDir, ".internal", "native-runs");
  const marker = (await readdir(root)).find((name) =>
    name.endsWith(".lost-removal.json")
  );
  expect(marker).toBeDefined();
  await writeFile(join(root, `${marker}.interrupted.tmp`), "{}", {
    mode: 0o600,
  });
  await writeFile(join(root, "unrelated.tmp"), "{}", { mode: 0o600 });
  await remove({ ...opts, expected: run });
  expect(await load(opts)).toBeNull();
  expect(await nativeLostRemovalRecorded({ ...opts, run })).toBe(false);
  const left = await readdir(root);
  expect(left.some((name) => name.startsWith(marker as string))).toBe(false);
  expect(left).toContain("unrelated.tmp");
  // Clearing nothing is not an error.
  await clearNativeLostRemoval(opts);
});

test("exclusive project/branch mapping roundtrips and exact cleanup preserves other branch", async () => {
  const opts = await fixture();
  expect(await load(opts)).toBeNull();
  await save({ ...opts, run });
  expect(await load(opts)).toEqual(run);
  await expect(save({ ...opts, run })).rejects.toThrow();
  await save({
    ...opts,
    branch: "other",
    run: { ...run, run: "e".repeat(32) },
  });
  await expectClosedRefusal(
    remove({ ...opts, expected: { ...run, owner: "e".repeat(32) } }),
    "owned by another run"
  );
  expect(await load(opts)).toEqual(run);
  await remove({ ...opts, expected: run });
  expect(await load(opts)).toBeNull();
  expect((await load({ ...opts, branch: "other" }))?.run).toBe("e".repeat(32));
});
test("retained run mapping is replaced only by the same confirmed owner", async () => {
  const opts = await fixture();
  await save({ ...opts, run });
  const resumed = {
    ...run,
    effectiveEnvName: null,
    profiles: [],
    aws: null,
  };
  await expect(
    save({ ...opts, run: resumed, expected: { ...run, owner: "f".repeat(32) } })
  ).rejects.toThrow();
  await expect(
    save({
      ...opts,
      run: { ...resumed, run: "f".repeat(32) },
      expected: run,
    })
  ).rejects.toThrow();
  expect(await load(opts)).toEqual(run);
  await save({ ...opts, run: resumed, expected: run });
  expect(await load(opts)).toEqual(resumed);
  await expect(
    save({ ...opts, run: resumed, expected: run })
  ).rejects.toThrow();
  expect(await load(opts)).toEqual(resumed);
});
const directLive = {
  ...run,
  effectiveEnvName: null,
  profiles: [],
  aws: null,
  direct: { phase: "running", boot: "01020304-5555-4666-a777-123456789abc" },
} as const;
const directIdle = {
  ...directLive,
  direct: { phase: "idle", boot: null },
} as const;

test("Direct shutdown observes idle published between open and stat", async () => {
  const opts = await fixture();
  await save({ ...opts, run: directLive });
  expect(await directRunStopped(opts, directLive)).toBe(false);
  const stopped = await directRunStopped(opts, directLive, {
    afterOpen: () => save({ ...opts, expected: directLive, run: directIdle }),
  });
  expect(stopped).toBe(true);
  expect(await load(opts)).toEqual(directIdle);
});

test.each([
  "missing",
  "alias",
  "linked",
  "mode",
  "invalid",
  "replaced",
])("Direct shutdown refuses a %s publication without a second retry", async (fault) => {
  const opts = await fixture();
  await save({ ...opts, run: directLive });
  let reopens = 0;
  const publish = () =>
    save({ ...opts, expected: directLive, run: directIdle });
  await expectClosedRefusal(
    directRunStopped(opts, directLive, {
      afterOpen: async (path) => {
        await publish();
        if (fault === "missing") {
          await rm(path);
        } else if (fault === "alias") {
          await rename(path, `${path}.other`);
          await symlink(`${path}.other`, path);
        } else if (fault === "linked") {
          await link(path, `${path}.other`);
        } else if (fault === "mode") {
          await chmod(path, 0o644);
        } else if (fault === "invalid") {
          await writeFile(path, "{}");
        }
      },
      beforeReopen: async () => {
        reopens++;
        if (fault === "replaced") {
          await save({ ...opts, expected: directIdle, run: directIdle });
        }
      },
    }),
    "Native project run mapping"
  );
  expect(reopens).toBe(fault === "replaced" || fault === "invalid" ? 1 : 0);
});

test("Direct shutdown accepts only this boot or the same selection at idle", async () => {
  const opts = await fixture();
  await save({ ...opts, run: directLive });
  const error = "Native project run mapping";
  const otherBoot = {
    ...directLive,
    direct: {
      ...directLive.direct,
      boot: "11111111-5555-4666-a777-123456789abc",
    },
  };
  await expectClosedRefusal(directRunStopped(opts, otherBoot), error);
  await expectClosedRefusal(directRunStopped(opts, directIdle), error);
  await save({ ...opts, expected: directLive, run: directIdle });
  for (const change of [
    { run: "e".repeat(32) },
    { owner: "f".repeat(32) },
    { planId: "1".repeat(64) },
    { namespace: "2".repeat(64) },
    { profiles: ["other"] },
  ]) {
    await expectClosedRefusal(
      directRunStopped(opts, { ...directLive, ...change }),
      error
    );
  }
  expect(await directRunStopped(opts, directLive)).toBe(true);
});

test("Direct shutdown rejects a changed native home during publication", async () => {
  const opts = await fixture();
  await save({ ...opts, run: directLive });
  await expectClosedRefusal(
    directRunStopped(opts, directLive, {
      afterOpen: () => save({ ...opts, expected: directLive, run: directIdle }),
      beforeReopen: async () => {
        await rename(opts.nativeHome, `${opts.nativeHome}-old`);
        await mkdir(opts.nativeHome);
      },
    }),
    "Native project run mapping"
  );
});

test("concurrent admission has one publisher and state stays ignored", async () => {
  const opts = await fixture();
  const results = await Promise.allSettled([
    save({ ...opts, run }),
    save({ ...opts, run }),
  ]);
  expect(results.filter((r) => r.status === "fulfilled")).toHaveLength(1);
  expect(
    await readFile(
      join(opts.projectDir, ".internal/native-runs/.gitignore"),
      "utf8"
    )
  ).toBe("*\n");
  expect(await load(opts)).toEqual(run);
});
test("changed candidate home or project directory identity refuses", async () => {
  const opts = await fixture();
  await save({ ...opts, run });
  await rename(opts.nativeHome, `${opts.nativeHome}-old`);
  await mkdir(opts.nativeHome);
  await expect(load(opts)).rejects.toThrow();
});
test("malformed ownership, symlink storage and foreign contents refuse", async () => {
  const opts = await fixture();
  await expect(
    save({ ...opts, run: { ...run, run: "../other" } })
  ).rejects.toThrow();
  await symlink(opts.nativeHome, join(opts.projectDir, ".internal"));
  await expect(save({ ...opts, run })).rejects.toThrow();
  await rm(join(opts.projectDir, ".internal"));
  await save({ ...opts, run });
  const dir = join(opts.projectDir, ".internal/native-runs");
  const name = (await readdir(dir)).find((x) => x.endsWith(".json"));
  expect(name).toBeDefined();
  await writeFile(join(dir, name ?? "absent"), "{}");
  await expectClosedRefusal(
    load(opts),
    "Native project run mapping is unsafe, changed, or owned by another run"
  );
});

test("repeated confirmed retirement is idempotent without deleting a replacement", async () => {
  const opts = await fixture();
  await save({ ...opts, run });
  await remove({ ...opts, expected: run });
  await remove({ ...opts, expected: run });
  const replacement = { ...run, run: "f".repeat(32) };
  await save({ ...opts, run: replacement });
  await expect(remove({ ...opts, expected: run })).rejects.toThrow();
  expect(await load(opts)).toEqual(replacement);
});

test("absent mapping does not excuse another owner's cleanup lock", async () => {
  const opts = await fixture();
  await save({ ...opts, run });
  const dir = join(opts.projectDir, ".internal/native-runs");
  const name = (await readdir(dir)).find((value) => value.endsWith(".json"));
  expect(name).toBeDefined();
  await remove({ ...opts, expected: run });
  const lock = join(dir, (name ?? "missing.json").replace(".json", ".lock"));
  await mkdir(lock);
  await expect(remove({ ...opts, expected: run })).rejects.toThrow();
  expect(
    (await readdir(dir)).includes(
      (name ?? "missing.json").replace(".json", ".lock")
    )
  ).toBe(true);
});

test("environment selection distinguishes legacy, explicit base and overlay metadata", async () => {
  for (const selected of [undefined, null, "qa"]) {
    const opts = await fixture();
    const mapped =
      selected === undefined ? run : { ...run, effectiveEnvName: selected };
    await save({ ...opts, run: mapped });
    expect(await load(opts)).toEqual(mapped);
    await remove({ ...opts, expected: mapped });
  }
  const opts = await fixture();
  await expect(
    save({ ...opts, run: { ...run, effectiveEnvName: "../qa" } })
  ).rejects.toThrow();
});

test("stored overlay names cannot normalize to a different selection", async () => {
  const opts = await fixture();
  for (const effectiveEnvName of [
    "QA",
    "qa_env",
    "qa--env",
    "-qa",
    "qa-",
    "qa.local",
    "a".repeat(129),
  ]) {
    await expect(
      save({ ...opts, run: { ...run, effectiveEnvName } })
    ).rejects.toThrow();
  }
  await save({ ...opts, run: { ...run, effectiveEnvName: "qa-local" } });
  expect((await load(opts))?.effectiveEnvName).toBe("qa-local");
});

test("AWS startup selection roundtrips without admitting credentials or ambient selectors", async () => {
  for (const aws of [
    null,
    { profile: "qa" },
    { profile: "qa", region: "us-east-1" },
  ]) {
    const opts = await fixture();
    const selected = { ...run, effectiveEnvName: "qa", aws };
    await save({ ...opts, run: selected });
    expect(await load(opts)).toEqual(selected);
    await remove({ ...opts, expected: selected });
  }
  for (const aws of [
    { profile: "../qa" },
    { profile: "qa", region: "not-a-region" },
    { profile: "qa", AWS_SECRET_ACCESS_KEY: "synthetic-rejected" },
    { profile: "qa", region: "us-east-1", credentials: "synthetic-rejected" },
  ]) {
    const opts = await fixture();
    await expect(
      save({ ...opts, run: { ...run, effectiveEnvName: null, aws } })
    ).rejects.toThrow();
    expect(await load(opts)).toBeNull();
  }
});

test("gcloud file-mode selector roundtrips only as an exact public mode", async () => {
  const opts = await fixture();
  const selected = {
    ...run,
    effectiveEnvName: "qa",
    aws: null,
    profiles: [],
    gcloud: { mode: "file" as const },
  };
  await save({ ...opts, run: selected });
  expect(await load(opts)).toEqual(selected);
  await remove({ ...opts, expected: selected });
  for (const gcloud of [
    null,
    { mode: "token" },
    { mode: "file", account: "synthetic-rejected" },
    { refresh_token: "synthetic-rejected" },
  ]) {
    const opts = await fixture();
    await expect(
      save({
        ...opts,
        run: {
          ...run,
          effectiveEnvName: null,
          aws: null,
          profiles: [],
          gcloud,
        } as any,
      })
    ).rejects.toThrow();
    expect(await load(opts)).toBeNull();
  }
});

test("profile selectors roundtrip canonically while legacy absence stays unknown", async () => {
  const opts = await fixture();
  const selected = {
    ...run,
    effectiveEnvName: null,
    aws: null,
    profiles: ["qa", "worker"],
  };
  await save({ ...opts, run: selected });
  expect(await load(opts)).toEqual(selected);
  await remove({ ...opts, expected: selected });
  for (const profiles of [
    ["worker", "qa"],
    ["qa", "qa"],
    [""],
    ["bad\nprofile"],
  ]) {
    await expect(
      save({ ...opts, run: { ...selected, profiles } })
    ).rejects.toThrow();
  }
  await save({ ...opts, run });
  expect((await load(opts))?.profiles).toBeUndefined();
});

test("the unmanaged environment marker roundtrips only beside a named env", async () => {
  const opts = await fixture();
  const selected = {
    ...run,
    effectiveEnvName: "qa",
    aws: null,
    profiles: [],
    unmanagedEnvironment: true as const,
  };
  await save({ ...opts, run: selected });
  expect(await load(opts)).toEqual(selected);
  await remove({ ...opts, expected: selected });
  for (const invalid of [
    { ...selected, unmanagedEnvironment: false },
    { ...selected, effectiveEnvName: null },
    { ...run, effectiveEnvName: "qa", unmanagedEnvironment: true },
  ]) {
    await expect(save({ ...opts, run: invalid as never })).rejects.toThrow();
    expect(await load(opts)).toBeNull();
  }
});

test("environment markers roundtrip once, beside a named env, with optional selectors", async () => {
  const selected = {
    ...run,
    effectiveEnvName: "qa",
    aws: null,
    profiles: [],
  };
  for (const extra of [
    { baseOnlyEnvironment: true },
    { baseOnlyEnvironment: true, gcloud: { mode: "file" } },
    {
      baseOnlyEnvironment: true,
      gcloud: { mode: "file" },
      runtimeMetadata: true,
    },
    { unmanagedEnvironment: true, runtimeMetadata: true },
  ]) {
    const opts = await fixture();
    const mapping = { ...selected, ...extra };
    await save({ ...opts, run: mapping as never });
    expect(await load(opts)).toEqual(mapping as never);
  }
  for (const invalid of [
    { ...selected, baseOnlyEnvironment: true, unmanagedEnvironment: true },
    { ...selected, baseOnlyEnvironment: false },
    { ...selected, effectiveEnvName: null, baseOnlyEnvironment: true },
    { ...run, effectiveEnvName: "qa", baseOnlyEnvironment: true },
  ]) {
    const opts = await fixture();
    await expect(save({ ...opts, run: invalid as never })).rejects.toThrow();
    expect(await load(opts)).toBeNull();
  }
});

test("startup env markers and their later availability follow the managed env files", () => {
  const base = "/project/.hack/hack.env.default.yaml";
  const overlay = "/project/.hack/hack.env.qa.yaml";
  const local = "/project/.hack/hack.env.qa.local.yaml";
  expect(
    nativeRunEnvironmentMarkers({
      effectiveEnvName: null,
      environmentFiles: [],
    })
  ).toEqual({});
  expect(
    nativeRunEnvironmentMarkers({
      effectiveEnvName: "qa",
      environmentFiles: [],
    })
  ).toEqual({ unmanagedEnvironment: true });
  expect(
    nativeRunEnvironmentMarkers({
      effectiveEnvName: "qa",
      environmentFiles: [base],
    })
  ).toEqual({ baseOnlyEnvironment: true });
  expect(
    nativeRunEnvironmentMarkers({
      effectiveEnvName: "qa",
      environmentFiles: [base, local],
    })
  ).toEqual({});
  const available = (
    markers: Record<string, true>,
    environmentFiles: string[]
  ) =>
    nativeRunEnvironmentAvailable({
      run: { effectiveEnvName: "qa", ...markers },
      environmentFiles,
    });
  // Recorded with the overlay: it must still exist.
  expect(available({}, [base, overlay])).toBe(true);
  expect(available({}, [base])).toBe(false);
  expect(available({}, [])).toBe(false);
  // Recorded base-only: the overlay must still be absent.
  expect(available({ baseOnlyEnvironment: true }, [base])).toBe(true);
  expect(available({ baseOnlyEnvironment: true }, [base, overlay])).toBe(false);
  expect(available({ baseOnlyEnvironment: true }, [base, local])).toBe(false);
  // Recorded without managed env files: there must still be none.
  expect(available({ unmanagedEnvironment: true }, [])).toBe(true);
  expect(available({ unmanagedEnvironment: true }, [overlay])).toBe(false);
  expect(available({ unmanagedEnvironment: true }, [base])).toBe(false);
  // A base selection needs nothing; a legacy mapping never qualifies.
  expect(
    nativeRunEnvironmentAvailable({
      run: { effectiveEnvName: null },
      environmentFiles: [],
    })
  ).toBe(true);
  expect(
    nativeRunEnvironmentAvailable({ run: {}, environmentFiles: [overlay] })
  ).toBe(false);
});

test("restart intent survives mapping retirement and refuses mismatched removal", async () => {
  const {
    loadNativeRestartIntent,
    saveNativeRestartIntent,
    removeNativeRestartIntent,
  } = await import("../src/backends/native-project-run.ts");
  const opts = await fixture();
  const intent = {
    phase: "prepared" as const,
    run,
    finalization: {
      version: 1 as const,
      attempt: "e".repeat(32),
      scope: "f".repeat(64),
      run: run.run,
      owner: run.owner,
      namespace: run.namespace,
      planId: run.planId,
    },
  };
  await save({ ...opts, run });
  await saveNativeRestartIntent({ ...opts, intent });
  await remove({ ...opts, expected: run });
  expect(await load(opts)).toBeNull();
  expect(await loadNativeRestartIntent(opts)).toEqual(intent);
  await expect(saveNativeRestartIntent({ ...opts, intent })).rejects.toThrow();
  await expect(
    removeNativeRestartIntent({
      ...opts,
      expected: {
        ...intent,
        finalization: { ...intent.finalization, attempt: "1".repeat(32) },
      },
    })
  ).rejects.toThrow();
  expect(await loadNativeRestartIntent(opts)).toEqual(intent);
  await removeNativeRestartIntent({ ...opts, expected: intent });
  expect(await loadNativeRestartIntent(opts)).toBeNull();
});
test("restart operation lock excludes overlap and releases at readiness", async () => {
  const { withNativeRestartLock } = await import(
    "../src/backends/native-project-run.ts"
  );
  const opts = await fixture();
  await withNativeRestartLock(opts, async (release) => {
    await expectClosedRefusal(
      withNativeRestartLock(opts, () => Promise.resolve()),
      "already owned"
    );
    await release();
    expect(
      await withNativeRestartLock(opts, () => Promise.resolve("next"))
    ).toBe("next");
  });
});

test("unbounded profile selections are a coded configuration refusal", () => {
  expect(normalizeNativeProfiles(["b", "a", "b"])).toEqual(["a", "b"]);
  for (const profiles of [
    ["x".repeat(300)],
    [""],
    ["bad\u0000name"],
    Array.from({ length: 65 }, (_, index) => `p${index}`),
  ]) {
    expectCodedThrow(
      () => normalizeNativeProfiles(profiles),
      "E_CONFIG_INVALID",
      "Native profiles require at most 64 bounded nonempty names."
    );
  }
});

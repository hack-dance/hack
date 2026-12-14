import { expect, test } from "bun:test";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { expectExit } from "./e2e/harness.ts";
import { profileStopArgs } from "./e2e/scenarios/native-compose-endpoint-settlement.ts";
import { fixture, invoke, state } from "./helpers/native-compose-command.ts";

/**
 * Drive the source CLI through both HACK-2141 call sites. The synthetic engine
 * keeps the placeholder for a whole failing query, then returns its owned ID.
 * Each case must fail if its command-level opt-in/wrapper is removed.
 */
for (const phase of ["readiness", "prepared-guard"] as const) {
  test(`source CLI up reacquires a next-query endpoint at ${phase}`, async () => {
    const root = await fixture("", false, { noHooks: true });
    const path = join(root, ".hack/hack.project.json");
    const source = await Bun.file(path).json();
    source.services.web.restart = { kind: "on-failure", max_retries: 2 };
    await Bun.write(path, JSON.stringify(source));
    await Bun.write(
      join(root, "restart-placeholder-next-query"),
      JSON.stringify({ phase })
    );

    const result = await invoke(root, ["up", "--detach", "--json"], 10_000);
    expect(result.code, result.stderr + result.stdout).toBe(0);
    expect(JSON.parse(result.stdout)).toMatchObject({
      ok: true,
      data: { status: "ready" },
    });
    const scans = (
      await Bun.file(join(root, "restart-placeholder-scans")).text()
    )
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    expect(scans.slice(0, phase === "readiness" ? 4 : 5)).toEqual(
      phase === "readiness"
        ? [
            { scan: 0, shape: "placeholder" },
            { scan: 1, shape: "placeholder" },
            { scan: 2, shape: "member" },
            { scan: 3, shape: "member" },
          ]
        : [
            { scan: 0, shape: "member" },
            { scan: 1, shape: "member" },
            { scan: 2, shape: "placeholder" },
            { scan: 3, shape: "member" },
            { scan: 4, shape: "member" },
          ]
    );
    const requests = (await Bun.file(join(root, "requests")).text())
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    expect(
      requests.filter(
        (args: string[]) => args[0] === "compose" && args.includes("up")
      )
    ).toHaveLength(1);
    expect(await state(root)).toMatchObject({ pending: false, stopped: false });
  }, 30_000);
}

for (const mode of ["once", "twice", "always"] as const) {
  test(`source CLI up handles a Docker readiness read that stalls ${mode}`, async () => {
    const root = await fixture("", false, {
      noHooks: true,
      onDocker: `
        const stalls=root+"/stalled-readiness-reads";
        if (args[0]===${JSON.stringify(mode === "once" ? "network" : "container")} && args[1]===${JSON.stringify(mode === "once" ? "ls" : "inspect")} &&
            await Bun.file(engine).exists() && await Bun.file(root+"/stall-readiness").exists() &&
            (${mode === "always"} || !await Bun.file(stalls).exists() ||
              (${mode === "twice"} && await Bun.file(stalls).text()==="inspect\\n"))) {
          await appendFile(stalls,args[1]+"\\n");
          // Hold the fake read until the CLI times it out and reaps it.
          await Bun.sleep(60_000);
        }
      `,
    });
    const fault = join(root, "stall-readiness");
    await Bun.write(fault, "");
    const args = ["up", "--detach", "--json"];
    const result = await invoke(root, args, 6000, 25_000);
    const stalls = await Bun.file(join(root, "stalled-readiness-reads")).text();
    const prefix = "Native Compose readiness retry: ";
    const retries = result.stderr
      .split("\n")
      .filter((line) => line.startsWith(prefix))
      .map((line) => JSON.parse(line.slice(prefix.length)));
    expect(retries, result.stdout).toHaveLength(mode === "once" ? 1 : 2);
    const [initial, second] = retries;
    expect(initial).toEqual({
      ...(mode === "once"
        ? { read: "network ls" }
        : {
            read: "container inspect",
            targets: ["c".repeat(12)],
            target_count: 1,
          }),
      duration_ms: expect.any(Number),
      remaining_ms: expect.any(Number),
      attempt: 0,
    });
    expect(initial.duration_ms).toBeGreaterThan(0);
    expect(initial.remaining_ms).toBeGreaterThan(0);
    expect(initial.duration_ms + initial.remaining_ms).toBeLessThanOrEqual(
      6000
    );
    if (mode !== "once") {
      expect(second).toEqual({
        ...initial,
        duration_ms: expect.any(Number),
        remaining_ms: expect.any(Number),
        attempt: 1,
      });
      expect(second.duration_ms).toBeGreaterThan(0);
      expect(second.remaining_ms).toBeGreaterThan(0);
      expect(second.remaining_ms).toBeLessThan(initial.remaining_ms);
    }
    if (mode !== "always") {
      expect(result.code, result.stderr + result.stdout).toBe(0);
      expect(JSON.parse(result.stdout)).toMatchObject({
        ok: true,
        data: { status: "ready" },
      });
      expect(stalls).toBe(mode === "once" ? "ls\n" : "inspect\ninspect\n");
      expect(await state(root)).toMatchObject({
        pending: false,
        stopped: false,
      });
    } else {
      expect(result.code, result.stderr + result.stdout).toBe(1);
      expect(JSON.parse(result.stdout)).toMatchObject({
        ok: false,
        error: {
          code: "E_RECOVERY_REQUIRED",
          detail: {
            native_compose_effect_refusal: {
              stage: "compose-readiness",
              reason: "probe-timeout",
              read: "container inspect",
              targets: ["c".repeat(12)],
              target_count: 1,
              attempt: 2,
            },
          },
        },
      });
      const refusal = JSON.parse(result.stdout).error.detail
        .native_compose_effect_refusal;
      expect(refusal.duration_ms).toBeGreaterThan(0);
      // The final scan is bounded by the original 6 s startup budget.
      expect(refusal.remaining_ms).toBeGreaterThanOrEqual(0);
      expect(refusal.remaining_ms).toBeLessThan(second.remaining_ms);
      // Exercise the same formatter that reports a failed fresh profile start in CI.
      expect(() =>
        expectExit({
          result: {
            ...result,
            exitCode: result.code,
            command: "hack up",
            timedOut: false,
            durationMs: 0,
            combined: result.stdout + result.stderr,
          },
          codes: [0],
          message: "Profile startup 1/50",
        })
      ).toThrow(result.stdout.trim());
      expect(stalls).toBe("inspect\ninspect\ninspect\n");
      const replay = await invoke(root, args, 6000);
      expect(replay.code, replay.stderr + replay.stdout).toBe(1);
      expect(JSON.parse(replay.stdout)).toMatchObject({
        ok: false,
        error: { code: "E_CONFIG_INVALID" },
      });
      await rm(fault);
      expect(await state(root)).toMatchObject({ pending: true });
      const stop = profileStopArgs({
        exitCode: result.code,
        timedOut: false,
        stdout: result.stdout,
      });
      expect(stop).toEqual(["down", "--recover", "--json"]);
      const down = await invoke(root, stop, 6000);
      expect(down.code, down.stderr + down.stdout).toBe(0);
      expect(await state(root)).toMatchObject({
        pending: false,
        stopped: true,
      });
    }
    const requests = (await Bun.file(join(root, "requests")).text())
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    expect(
      requests.filter(
        (args: string[]) => args[0] === "compose" && args.includes("up")
      )
    ).toHaveLength(1);
    if (mode !== "once") {
      // Every timeout invalidates the entire scan. A local retry of just
      // the failed inspect would reuse inventory and miss a changed owner.
      const afterUp = requests.slice(
        1 +
          requests.findIndex(
            (args: string[]) => args[0] === "compose" && args.includes("up")
          )
      );
      expect(
        afterUp.slice(0, 6).map((args: string[]) => args.slice(0, 2))
      ).toEqual(
        Array.from({ length: 3 }, () => [
          ["container", "ls"],
          ["container", "inspect"],
        ]).flat()
      );
    }
  }, 40_000);
}

test("the profile fixture uses ordinary cleanup for unrelated or unconfirmed failures", () => {
  const refusal = { stage: "compose-readiness", reason: "probe-timeout" };
  const report = (detail: typeof refusal) =>
    JSON.stringify({
      ok: false,
      error: {
        code: "E_RECOVERY_REQUIRED",
        detail: { native_compose_effect_refusal: detail },
      },
    });
  const result = { exitCode: 1, timedOut: false, stdout: report(refusal) };
  for (const other of [
    undefined,
    { ...result, exitCode: 0 },
    { ...result, timedOut: true },
    { ...result, stdout: "{" },
    { ...result, stdout: report({ ...refusal, stage: "compose-child" }) },
    { ...result, stdout: report({ ...refusal, reason: "resource-ownership" }) },
  ]) {
    expect(profileStopArgs(other)).toEqual(["down", "--json"]);
  }
});

test("successful slow Docker reads keep the first readiness scan", async () => {
  const root = await fixture("", false, {
    noHooks: true,
    onDocker: `
      if (args[0]==="container" && args[1]==="inspect" && await Bun.file(engine).exists()) {
        const file = Bun.file(root+"/slow-reads");
        if (!await file.exists() || await file.text()==="read\\n") {
          await appendFile(root+"/slow-reads","read\\n");
          await Bun.sleep(1000);
        }
      }
    `,
  });
  const result = await invoke(root, ["up", "--detach", "--json"], 6000, 25_000);
  expect(result.code, result.stderr + result.stdout).toBe(0);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: true,
    data: { status: "ready" },
  });
  expect(await Bun.file(join(root, "slow-reads")).text()).toBe("read\nread\n");
  expect(result.stderr).not.toContain("Native Compose readiness retry: ");
  expect(await state(root)).toMatchObject({ pending: false, stopped: false });
}, 35_000);

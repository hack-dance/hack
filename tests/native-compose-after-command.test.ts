import { expect, test } from "bun:test";
import { join } from "node:path";
import { fixture, invoke, state } from "./helpers/native-compose-command.ts";

test("source CLI runs ordered finite after hooks only after exact generation readiness and then commits ready", async () => {
  const root = await fixture(
    'if(!(await Bun.file("engine").exists())||process.env.TOKEN!=="host")process.exit(43); await Bun.write("after-value",process.env.HOST_ONLY??""); await import("node:fs/promises").then(m=>m.appendFile("order","after-exec\\n"));'
  );
  const result = await invoke(root);
  expect(result.code).toBe(0);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: true,
    data: { status: "ready" },
  });
  expect(await Bun.file(join(root, "order")).text()).toBe(
    "before\nengine-ready\nafter-exec\nafter-shell\n"
  );
  expect(await Bun.file(join(root, "after-value")).text()).toBe("host");
  expect(await Bun.file(join(root, "engine")).json()).toMatchObject({
    services: { web: { environment: { TOKEN: "global" } } },
  });
  expect(await state(root)).toMatchObject({
    pending: false,
    beforeHooksPending: false,
    hostHookPhase: null,
    stopped: false,
  });
}, 20_000);

test("nonzero after hook preserves exit 17, skips later hooks and retains an explicitly stoppable pending engine", async () => {
  const root = await fixture("process.exit(17)");
  const result = await invoke(root);
  expect(result.code).toBe(17);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: false,
    error: { code: "E_LIFECYCLE_FAILED" },
  });
  expect(await Bun.file(join(root, "order")).text()).toBe(
    "before\nengine-ready\n"
  );
  expect(await state(root)).toMatchObject({
    pending: true,
    beforeHooksPending: false,
    hostHookPhase: null,
    stopped: true,
    services: [{ service: "web", status: "running" }],
  });
  const plain = await invoke(root, ["down", "--json"]);
  expect(plain.code).toBe(1);
  expect(JSON.parse(plain.stdout).error.code).toBe("E_RECOVERY_REQUIRED");
  expect(await Bun.file(join(root, "engine")).exists()).toBe(true);
  const down = await invoke(root, ["down", "--recover", "--json"]);
  expect(down.code).toBe(0);
  expect(JSON.parse(down.stdout)).toMatchObject({
    ok: true,
    data: { status: "stopped" },
  });
  expect(await state(root)).toMatchObject({ pending: false, stopped: true });
}, 20_000);

test("text output shows one scoped blocker for a failed authored after hook and its recovery stop", async () => {
  const root = await fixture("process.exit(17)");
  const result = await invoke(root, ["up", "--detach"]);
  expect(result.code, result.stderr).toBe(17);
  expect(result.stdout).toBe("");
  // HACK-2541: the shared start blocker replaces the closed sentence.
  expect(result.stderr).toEndWith(
    `! lifecycle  hook failed (after, exit 17)\n  stop the retained services, then fix the failing hook and retry this start. run:\n  hack down --path=${root} --recover\n`
  );
  expect(result.stderr).not.toContain("Native host after hook failed");
  expect(await state(root)).toMatchObject({ pending: true });
  // The printed command is the one that stops the retained pending engine.
  const down = await invoke(root, ["down", "--recover", "--json"]);
  expect(down.code).toBe(0);
  expect(await state(root)).toMatchObject({ pending: false, stopped: true });
}, 20_000);

test("failed engine startup never runs after hooks", async () => {
  const root = await fixture('await Bun.write("after-ran","unexpected")', true);
  const result = await invoke(root);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: false,
    error: { code: "E_STARTUP_INCOMPLETE" },
  });
  expect(await Bun.file(join(root, "after-ran")).exists()).toBe(false);
  expect(await Bun.file(join(root, "order")).text()).toBe("before\n");
}, 20_000);

test("a pending first start needs explicit recovery even when no service started", async () => {
  const root = await fixture("", true, { noHooks: true });
  const start = await invoke(root);
  expect(JSON.parse(start.stdout).error.code).toBe("E_STARTUP_INCOMPLETE");
  expect(await state(root)).toMatchObject({ pending: true, services: [] });
  const calls = () => Bun.file(join(root, "requests")).text();
  const before = await calls();
  const compiler = await Bun.file(join(root, "compiler-requests")).text();
  for (const args of [
    ["down", "--json"],
    ["down", "--remove-data", "--yes", "--json"],
  ]) {
    const result = await invoke(root, args);
    expect(result.code, result.stdout).toBe(1);
    const { error } = JSON.parse(result.stdout);
    expect(error).toMatchObject({
      code: "E_RECOVERY_REQUIRED",
      detail: { reason: "pending_operation", operation: "up" },
    });
    expect(error.message).toContain("down --recover");
    expect(result.stdout).not.toContain(root);
    if (args.includes("--remove-data")) {
      expect(error.message).toContain("--remove-data removed nothing");
    }
  }
  for (const args of [["down"], ["exec", "web", "--", "true"]]) {
    const text = await invoke(root, args);
    expect(text.code).toBe(1);
    expect(text.stderr).toContain(`hack ps --path=${root} --json`);
    expect(text.stderr).toContain(`hack down --path=${root} --recover`);
    expect(text.stderr).not.toContain("Nothing is running");
  }
  expect(await calls()).toBe(before);
  expect(await Bun.file(join(root, "compiler-requests")).text()).toBe(compiler);
  expect(await state(root)).toMatchObject({ pending: true, services: [] });
  const recovered = await invoke(root, ["down", "--recover", "--json"]);
  expect(recovered.code, recovered.stdout).toBe(0);
  expect(await state(root)).toMatchObject({ pending: false, stopped: true });
}, 30_000);

test("text output shows one scoped blocker for incomplete engine startup and its recovery stop", async () => {
  const root = await fixture('await Bun.write("after-ran","unexpected")', true);
  const result = await invoke(root, ["up", "--detach"]);
  expect(result.code, result.stderr).toBe(1);
  expect(result.stdout).toBe("");
  // HACK-2541: no closed E_STARTUP_INCOMPLETE sentence in text output.
  expect(result.stderr).toEndWith(
    `! project  startup incomplete · pending start retained\n  this start needs the pending start stopped first. run:\n  hack down --path=${root} --recover\n`
  );
  expect(result.stderr).not.toContain("E_STARTUP_INCOMPLETE");
  expect(await Bun.file(join(root, "after-ran")).exists()).toBe(false);
  const down = await invoke(root, ["down", "--recover", "--json"]);
  expect(down.code, down.stdout).toBe(0);
  expect(await state(root)).toMatchObject({ pending: false });
}, 20_000);

test("restart text output shows the same blocker as up for a failed authored after hook", async () => {
  const root = await fixture(
    'if(await Bun.file("fail-after").exists())process.exit(17)'
  );
  const started = await invoke(root, undefined, 5000);
  expect(started.code, started.stdout).toBe(0);
  await Bun.write(join(root, "fail-after"), "");
  const result = await invoke(root, ["restart"]);
  expect(result.code, result.stderr).toBe(17);
  // HACK-2541: restart reaches the same native start path as up.
  expect(result.stderr).toEndWith(
    `! lifecycle  hook failed (after, exit 17)\n  stop the retained services, then fix the failing hook and retry this start. run:\n  hack down --path=${root} --recover\n`
  );
  expect(await state(root)).toMatchObject({ pending: true });
  const down = await invoke(root, ["down", "--recover", "--json"]);
  expect(down.code, down.stdout).toBe(0);
  expect(await state(root)).toMatchObject({ pending: false, stopped: true });
}, 30_000);

test("restart text output shows the same blocker as up for incomplete engine startup", async () => {
  const root = await fixture("", false, {
    onDocker:
      'if(args[0]==="compose"&&args.includes("up")&&await Bun.file(root+"/fail-up").exists())process.exit(19);',
  });
  const started = await invoke(root, undefined, 5000);
  expect(started.code, started.stdout).toBe(0);
  await Bun.write(join(root, "fail-up"), "");
  const result = await invoke(root, ["restart"]);
  expect(result.code, result.stderr).toBe(1);
  // Before HACK-2541 restart printed the closed E_STARTUP_INCOMPLETE sentence.
  expect(result.stderr).toEndWith(
    `! project  startup incomplete · pending start retained\n  this start needs the pending start stopped first. run:\n  hack down --path=${root} --recover\n`
  );
  expect(result.stderr).not.toContain("E_STARTUP_INCOMPLETE");
  expect(await state(root)).toMatchObject({ pending: true });
  const down = await invoke(root, ["down", "--recover", "--json"]);
  expect(down.code, down.stdout).toBe(0);
  expect(await state(root)).toMatchObject({ pending: false });
}, 30_000);

test("after hook that stops an owned workload cannot commit or report ready", async () => {
  const root = await fixture('await Bun.write("unready","stopped")');
  const result = await invoke(root);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout).ok).toBe(false);
  expect(await state(root)).toMatchObject({
    pending: true,
    stopped: true,
    beforeHooksPending: false,
  });
}, 20_000);

test.each([
  "env",
  "source",
  "local",
] as const)("after %s changes cannot rebind the running generation or report ready", async (kind) => {
  const change = {
    env: 'await Bun.write(".hack/hack.env.default.yaml",JSON.stringify({version:1,environment:"default",secretsprovider:"project_key",values:{global:{TOKEN:"changed"}}}))',
    source:
      'const source=await Bun.file(".hack/hack.project.json").json();source.name="changed";await Bun.write(".hack/hack.project.json",JSON.stringify(source))',
    local:
      'await Bun.write(".hack/hack.local.json",JSON.stringify({schema_version:1}))',
  };
  const root = await fixture(change[kind]);
  const result = await invoke(root);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout).ok).toBe(false);
  expect(await state(root)).toMatchObject({
    pending: true,
    stopped: true,
    hostHookPhase: null,
  });
  expect(await Bun.file(join(root, "engine")).json()).toMatchObject({
    services: { web: { environment: { TOKEN: "global" } } },
  });
}, 20_000);

test("source CLI run refuses an after-only host lifecycle before engine or hook effects", async () => {
  const root = await fixture('await Bun.write("after-ran","unexpected")');
  const path = join(root, ".hack/hack.project.json");
  const authored = await Bun.file(path).json();
  authored.host.up.before = [];
  await Bun.write(path, JSON.stringify(authored));
  const result = await invoke(root, ["run", "web", "--", "synthetic"]);
  expect(result.code).toBe(1);
  expect(`${result.stdout}\n${result.stderr}`).toContain(
    "E_NATIVE_PROJECT_UNSUPPORTED"
  );
  for (const name of ["order", "after-ran", "engine"]) {
    expect(await Bun.file(join(root, name)).exists()).toBe(false);
  }
}, 30_000);

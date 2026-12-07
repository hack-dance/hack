import { expect, test } from "bun:test";
import { join, resolve } from "node:path";
import { fixture, state } from "./helpers/native-compose-command.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * The Docker stand-in's `compose logs --follow`: it marks that it is running,
 * prints one line and then waits, as a real follower does, until a signal
 * ends it.
 */
const FOLLOWER = `
if(args[0]==="compose" && args.includes("logs")) {
 console.log("web-1  | following");
 await Bun.write(root+"/following","yes");
 await new Promise(()=>{});
}
`;

async function requests(root: string): Promise<string[][]> {
  const text = await Bun.file(join(root, "requests")).text();
  return text
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as string[]);
}

test.skipIf(!Bun.which("python3"))(
  "Ctrl-C in an interactive terminal stops a foreground hack up (HACK-3014)",
  async () => {
    // A real pseudo-terminal: the log follower becomes the terminal's
    // foreground process group, so the interrupt reaches the follower and
    // not the CLI process that has to stop the project.
    const root = await fixture("", false, {
      noHooks: true,
      onDocker: FOLLOWER,
    });
    const child = Bun.spawn(
      [
        "python3",
        resolve(import.meta.dir, "fixtures/terminal-interrupt-pty.py"),
        `file:${join(root, "following")}`,
        "60",
        process.execPath,
        resolve(import.meta.dir, "../index.ts"),
        "--path",
        root,
        "up",
      ],
      {
        cwd: root,
        env: privateCliEnv({
          root,
          env: {
            LANG: "C",
            PATH: `${root}:/usr/bin:/bin`,
            HACK_HOME: join(root, "home"),
            HACK_GLOBAL_CONFIG_PATH: join(root, "global.json"),
            HACK_CONFIG_COMPILER_BINARY: join(root, "compiler"),
            HACK_RUNTIME_BACKEND: "compose",
            HACK_LOGGER: "console",
            HACK_COMPOSE_STARTUP_TIMEOUT_MS: "5000",
            NO_COLOR: "1",
            TERM: "dumb",
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(stderr).toBe("");
    expect(exitCode).toBe(0);
    const outcome = JSON.parse(stdout) as {
      exit: number | null;
      pressed: boolean;
      output: string;
    };
    expect(outcome.pressed).toBe(true);
    expect(outcome.output).toMatch(/up in \d/);
    expect(outcome.output).toContain("web-1  | following");
    expect(outcome.exit).toBe(130);
    expect(outcome.output).toMatch(/services\s+stopped/);

    const composeCommands = (await requests(root))
      .filter((args) => args[0] === "compose")
      .map((args) => args.find((arg) => ["up", "logs", "down"].includes(arg)));
    expect(composeCommands).toEqual(["up", "logs", "down"]);
    expect(await state(root)).toMatchObject({ stopped: true, pending: false });
  },
  90_000
);

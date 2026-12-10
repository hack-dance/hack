import { activityCommand } from "../commands/activity.ts";
import { agentCommand } from "../commands/agent.ts";
import { autostartCommand } from "../commands/autostart.ts";
import { branchCommand } from "../commands/branch.ts";
import { commandsCommand } from "../commands/commands.ts";
import { configCommand } from "../commands/config.ts";
import { crashCaptureCommand } from "../commands/crash-capture.ts";
import { daemonCommand } from "../commands/daemon.ts";
import { dataCommand } from "../commands/data.ts";
import { desktopCommand } from "../commands/desktop.ts";
import { devCommand } from "../commands/dev.ts";
import { dispatchCommand } from "../commands/dispatch.ts";
import { doctorCommand } from "../commands/doctor.ts";
import { envCommand, hostCommand } from "../commands/env.ts";
import { execSessionsCommand } from "../commands/exec-sessions.ts";
import { filesCommand } from "../commands/files.ts";
import { gatewayCommand } from "../commands/gateway.ts";
import { globalCommand } from "../commands/global.ts";
import { helpCommand } from "../commands/help.ts";
import { internalCommand } from "../commands/internal.ts";
import { logPipeCommand } from "../commands/log-pipe.ts";
import { mcpCommand } from "../commands/mcp.ts";
import { nativeCommand } from "../commands/native.ts";
import { nodeCommand } from "../commands/node.ts";
import {
  downCommand,
  execCommand,
  initCommand,
  logsCommand,
  openCommand,
  psCommand,
  pullCommand,
  restartCommand,
  runCommand,
  upCommand,
} from "../commands/project.ts";
import { projectCommand } from "../commands/project-admin.ts";
import { projectsCommand, statusCommand } from "../commands/projects.ts";
import { remoteCommand } from "../commands/remote.ts";
import { resourcesCommand } from "../commands/resources.ts";
import { secretsCommand } from "../commands/secrets.ts";
import { serviceCommand } from "../commands/service.ts";
import { sessionCommand } from "../commands/session.ts";
import { setupCommand } from "../commands/setup.ts";
import { sshCommand } from "../commands/ssh.ts";
import { theCommand } from "../commands/the.ts";
import { tuiCommand } from "../commands/tui.ts";
import { updateCommand } from "../commands/update.ts";
import { upgradeCommand } from "../commands/upgrade.ts";
import { usageCommand } from "../commands/usage.ts";
import { useCommand } from "../commands/use.ts";
import { versionCommand } from "../commands/version.ts";
import { xCommand } from "../commands/x.ts";
import { HACK_VERSION } from "../lib/hack-version.ts";
import { defineCli } from "./command.ts";
import { optNoInteractive } from "./options.ts";

export const CLI_SPEC = defineCli({
  name: "hack",
  version: HACK_VERSION,
  summary: "Local development without the port-collision tax",
  highlights: [
    "Run many projects and branches side by side, each at a real HTTPS hostname like https://myapp.hack.local.",
    "Manage project env and secrets safely.",
    "Sessions and lifecycle you can trust: up, down, restart, logs and doctor.",
  ] as const,
  globalOptions: [optNoInteractive],
  commands: [
    globalCommand,
    desktopCommand,
    statusCommand,
    usageCommand,
    projectsCommand,
    autostartCommand,
    projectCommand,
    initCommand,
    devCommand,
    upCommand,
    downCommand,
    restartCommand,
    psCommand,
    useCommand,
    pullCommand,
    tuiCommand,
    runCommand,
    execCommand,
    filesCommand,
    resourcesCommand,
    serviceCommand,
    execSessionsCommand,
    commandsCommand,
    logsCommand,
    openCommand,
    activityCommand,
    branchCommand,
    logPipeCommand,
    doctorCommand,
    crashCaptureCommand,
    daemonCommand,
    dispatchCommand,
    theCommand,
    secretsCommand,
    envCommand,
    hostCommand,
    configCommand,
    dataCommand,
    mcpCommand,
    setupCommand,
    nativeCommand,
    sessionCommand,
    sshCommand,
    agentCommand,
    gatewayCommand,
    nodeCommand,
    remoteCommand,
    internalCommand,
    xCommand,
    updateCommand,
    upgradeCommand,
    versionCommand,
    helpCommand,
  ],
} as const);

# Native engine (preview)

The native backend is a second way for Hack to run your project. It is a
preview for Apple Silicon macOS using **Hack VMM** (`hack-vmm` with `libkrun`).
Published stable Hack (`v4.3.1`) uses Docker Compose only. Today, the native
preview ships through the separate `hack-next` v5 candidate channel
(`v5.0.0-next.38`, invoked via `"$HOME/.hack-next/bin/hack-next"`): on Apple
Silicon macOS it selects **native unless overridden** with its receipt-owned
homes (set `HACK_RUNTIME_BACKEND=compose` to run the candidate on Compose,
which shares `~/.hack` with stable — stop stable `hackd` first); on Linux,
`hack-next` uses Compose only and refuses native. Existing Compose users can
keep Compose and their existing data; the future stable v5 default on Apple
Silicon stays conditional on qualification (see
[Turn on the native engine (preview)](../install.md#turn-on-the-native-engine-preview)).

Native setup, live log following, and full real-VM acceptance remain **under verification**;
start with disposable projects and synthetic data. See
[Prepare the runtime](setup.md) and [Follow service logs](log-follow.md).

## What it is

Hack needs something to run your services in. Today that is Docker Compose, which
needs a Docker app running on your machine.

With the native backend, Hack runs admitted project workloads as containers in a
lightweight Linux VM that Hack manages. You do not need Docker Desktop or OrbStack
on the Mac. The VM runs its own pinned Docker Engine; it does not use your host's
Docker app. Preparing that VM runtime is still a separate step.

It is not a different container format. Your images and your Compose file are the
same. Projects on native share the VM's resources.

Your project stays the same. The `.hack/` folder, the commands (`hack up`,
`hack down`, `hack logs`), and your env and secrets work on both backends.
Project file format (native-format `.hack/hack.config.json` with
`"schema_version": 1` vs legacy `.hack/docker-compose.yml`) and runtime engine
(`runtime.engine`: `compose` or `native`) are separate choices.

## What it is not

- **Separate channel and engine choice.** On the current `v5.0.0-next.38`
  candidate, invoking `"$HOME/.hack-next/bin/hack-next"` selects native on
  Apple Silicon unless overridden (`HACK_RUNTIME_BACKEND=compose`). Existing
  Compose users can keep Compose and their existing data; the future stable v5
  default on Apple Silicon remains conditional on qualification, and
  `runtime.engine` stays selectable per project or globally (do not write
  `runtime.engine` with stable `v4.3.1`).
- **Not for every platform.** It runs on Apple Silicon macOS only. Intel Macs,
  Linux and Windows use Compose.
- **Not a full replacement for Compose yet.** It supports a limited set of commands
  and Compose features. See [what works and known limits](limits.md).
- **Not a migration.** Trying native does not convert your project or move your
  data. Your `hack` setup is left alone.
- **Not proven faster or lighter.** We make no speed, memory or battery claim
  for native. Choose it to run without a Docker app, not for performance.
- **Not a sandbox.** It is a way to run a Compose file without a Docker app. It
  refuses some risky container settings (see below), but it is not a security
  boundary: do not rely on it to contain a project or a coding agent.
- **Shared resources.** Several projects can use the same VM. For a project
  with a Compose file, `up` can restart an idle pool to add an approved folder.
  If other projects use the pool, stop them first. A native-format start keeps
  the folders of an existing VM. See [project shares and limits](limits.md#other-limits).

## Control and traffic

For the Compose-file native frontend, the compiler prepares the workload plan and
the VM's container runtime runs the containers; published TCP traffic takes a
separate loopback path into the VM.

```mermaid
---
title: Native control and traffic
---
architecture-beta
  group host[Host]
  service frontend[Native frontend] in host
  service compiler[Config compiler] in host
  service provider[VM provider] in host
  service client[Local client] in host
  service publisher[Loopback publisher] in host
  group pool[VM pool]
  service workload[Service container] in pool
  service bridge[Application bridge] in pool
  compiler:R --> L:frontend
  frontend:B --> T:provider
  provider:B --> T:workload
  client:B --> T:publisher
  publisher:B --> T:bridge
  bridge:L --> R:workload
  align row compiler frontend
  align column frontend provider workload
  align column client publisher bridge
  align row workload bridge
```

The compiler does not carry application traffic. This picture covers published
TCP ports, not every routing mode or the authored frontend's separate capability
limits; see the [reference](reference.md) before selecting a workload.

The VM launcher is Hack's own bundled **Hack VMM** (`hack-vmm`, with
`libkrun.dylib`, `libkrunfw.5.dylib`, guest rootfs, and disk templates staged
directly in Apple Silicon v5 bundles). Setup verifies those bundled files and
lists the pinned engine, guest packages, image builder, and Caddy archives with
their hashes and sources before downloading anything; see
[prepare the native runtime](setup.md).

Native commands automatically reuse a short-lived resident
`hack-runtime-service` helper per native home (starting on demand during
`hack up`, `hack ps`, `hack exec`, and `hack down`, verifying build identity on
each request, and exiting after 15 seconds idle). Stopping the helper does not
stop your services or the VM. Native `hack up` returns once every container has
started while health checks and routes finish warming; use `hack up --wait` when
a script or hook needs every service ready and every route answering before
continuing.

## Why try it

What you get today:

- **No Docker Desktop install or licence.** Hack brings what it needs.
- **Ports stay on your machine.** A Compose port bound to every network interface
  (`0.0.0.0`) is narrowed to your own machine, so a dev service is not open to the
  network you are on.
- **You can limit where containers connect.** An optional list names the hosts your
  containers may reach.
- **Risky container settings are refused.** For example, `privileged: true` does not
  run.
- **Images are checked when pulled.** Hack verifies each image against its digest, a
  fingerprint of its exact contents.
- **Crashes are handled in the open.** Hack detects a crashed run and cleans it up
  with an explicit command. `hack down` keeps your data.
- **Separate data.** Each engine keeps its own volumes and images.

What you give up today:

- Following logs live as a verified native capability. `hack logs --follow` is
  available for testing; real-VM acceptance for authored and adopted projects
  is still pending.
- UDP ports.
- Automatic restart for services that publish a port.

Use Compose if you need any of these.

## Who should try it

Try it if you use an Apple Silicon Mac, you are comfortable testing preview software,
and you have a project you can afford to break. Start with a disposable project
and synthetic data.

Stay on Compose if you need every Compose feature, you work on Linux or an Intel
Mac, or the project holds data you cannot lose.

A native trial requires a supported Mac, supported workload features and a
separately prepared runtime.

```mermaid
---
title: Choosing a backend
---
flowchart TD
  platform{"Apple Silicon Mac?"}
  optin{"Try the preview?"}
  supported{"Workload supported?"}
  prepared{"Runtime prepared?"}
  compose["Use Compose"]
  setup["Prepare and review"]
  trial["Disposable native trial"]
  platform -- no --> compose
  platform -- yes --> optin
  optin -- no --> compose
  optin -- yes --> supported
  supported -- no --> compose
  supported -- yes --> prepared
  prepared -- no --> setup
  prepared -- yes --> trial
  class setup wait
```

Eligibility is permission to try a disposable workload, not a claim of feature
parity, production readiness or better performance.

## Where to go next

1. [Try native on Apple Silicon](start.md): prepare the runtime, run one project
   on native, and switch back.
2. [What works and known limits](limits.md).
3. [Reference](reference.md): the detailed pages, by topic.

# Native backend (beta)

The native backend is a second way for Hack to run your project. It is an opt-in
preview for Apple Silicon Macs, shipped through the separate `hack-next` channel.
`hack` uses Compose on every platform. `hack-next` selects native on Apple
Silicon macOS and Compose on Linux. To install it, see
[Try the native preview](../install.md#try-the-native-preview).

Native setup and live log following are **under verification**. Real-VM
acceptance remains pending; start with disposable projects and synthetic data.
See [Prepare the runtime](setup.md) and [Follow service logs](log-follow.md).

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
`hack down`, `hack logs`) and your env and secrets are the same on both backends.

## What it is not

- **Not the default.** Compose is the default backend. On Apple Silicon,
  `hack-next` selects native. Set `HACK_RUNTIME_BACKEND=compose` to run project
  commands through that launcher on Compose.
- **Not in the `hack` install.** It ships only through the separate `hack-next`
  channel. The release archives and the Homebrew formula do not contain it.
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
- **Shared resources.** Projects the pool was started with share its VM resources.
  A running pool's folders are fixed. When nothing uses the pool, `hack up` in
  another project restarts it once to add that folder. When another
  project is running, it refuses and names it: run `hack down` there first.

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

The VM provider is a pinned third-party release today. Setup lists it, with its
hash and source, before it downloads anything; see
[prepare the native runtime](setup.md). Hack's own VM launcher is planned to
replace it.

A native home can also run one small control process, the runtime service
(`hack-native service serve|status|stop`). It only answers who it is and whether
it is running: no `hack` command uses it yet, it never starts by itself, and
stopping it does not stop your services or the VM. The native backend reference
describes its commands under "The runtime service".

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
- **Safe to try.** `hack-next` installs beside `hack` with its own files under
  `~/.hack-next`. It does not edit your PATH or your `hack` install.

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

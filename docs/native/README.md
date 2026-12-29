# Native backend (beta)

The native backend is a second way for Hack to run your project. It is an opt-in
preview for Apple Silicon Macs powered by bundled **Hack VMM** (`hack-vmm` with
`libkrun`). Published stable `hack` (`v4.3.1`) uses Docker Compose only. The
separate `hack-next` v5 candidate channel (`v5.0.0-next.41`) uses native for
eligible new projects on Apple Silicon. By default, retained Compose
data keeps that project on Compose.

## What it is

On Apple Silicon, Hack can run a project in a Linux VM launched by
**Hack VMM** (`hack-vmm` with `libkrun` and `libkrunfw`). Eligible new native
projects get a Direct VM with no Docker daemon in the guest. An existing
pool project keeps the pool's Docker Engine and its own data. A project
with a Compose file can require access to the host Docker daemon to check
for existing data before startup.

Several projects can share a pool. For a project with a Compose file,
`up` can restart an idle pool to add an approved project folder. A native-format
start keeps the folders of an existing VM. See [project shares](limits.md#other-limits).

On the development branch, after the last project goes down, Hack releases
guest memory after 15 seconds. If the pool stays idle for another 15 minutes,
Hack stops the VM and keeps its data. A new `up` cancels the wait. Paused
projects still use the pool. The next `up` after a stop restarts the VM and
Docker Engine.

Your project stays the same. The `.hack/` folder, the commands (`hack up`,
`hack down`, `hack logs`), and your env and secrets work on both backends.
Project file format (native-format `.hack/hack.config.json` with
`"schema_version": 1` vs legacy `.hack/docker-compose.yml`) and engine choice
(`runtime.engine`: `compose` or `native`) are separate decisions.

## What it is not

- **Backend selection.** On Apple Silicon, `hack-next` honors explicit choices,
  then checks for existing data. Stop stable `hackd` before using the
  candidate on Compose. Both use the same `~/.hack` home by default.
- **Not in stable Hack.** It ships only through the separate `hack-next` channel.
  The stable release archives and the Homebrew formula do not contain it.
- **Not for every platform.** It runs on Apple Silicon macOS only. Intel Macs,
  Linux and Windows use Compose.
- **Not a full replacement for Compose yet.** It supports a limited set of commands
  and Compose features. See [what works and known limits](limits.md).
- **Not a migration.** Trying native does not convert your project or move your
  data. Your stable setup is left alone.
- **Not proven faster or lighter.** We have published no measurement that compares
  native with Compose, so we make no speed, memory or battery claims.
- **Not a wall between projects.** Projects in the same pool share VM resources.

## Control and traffic

For a Compose file on the shared pool, the compiler prepares the workload plan and
the provider manages containers; published TCP traffic takes a separate loopback
publisher and application-bridge path into the VM pool.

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
their hashes and sources before downloading anything; see [try it](try-it.md).

Native `hack up` returns once every container has started while health checks
and routes finish warming; pass `hack up --wait` when a script or hook must wait
until every service is ready and every route answers.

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
- **Separate installation.** Installing `hack-next` leaves your `PATH` and
  stable `hack` in place. Its native home is separate from the Compose home.

What you give up today:

- Following logs live as a verified native capability. `hack logs --follow` is
  available for testing; real-VM acceptance for authored and adopted projects
  is still pending.
- UDP ports.
- Automatic restart for services that publish a port.
- Setup-free pool use and local image builds. Run `hack native setup` for
  these workloads. Interactive `hack up` can offer it.

Use Compose if you need any of these.

## Who should try it

Try it if you use an Apple Silicon Mac, you are comfortable testing beta software,
and you have a project you can afford to break. Start with a disposable project
and synthetic data.

Stay on Compose if you need every Compose feature, you work on Linux or an Intel
Mac, or the project holds data you cannot lose.

Check the workload on a supported Mac. For eligible Direct VM projects with
prebuilt images, the runtime can be ready without shared pool setup. Check
source access and HTTPS routing separately.

```mermaid
---
title: Choosing a backend
---
flowchart TD
  platform{"Apple Silicon Mac?"}
  optin{"Try the beta?"}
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

1. [Try it](try-it.md): install, run one project on native, and switch back.
2. [What works and known limits](limits.md).
3. [Reference](reference.md): the detailed pages, by topic.

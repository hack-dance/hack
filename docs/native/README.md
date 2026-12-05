# Native backend

The native backend is Hack's Linux-VM engine for Apple Silicon Macs. On Apple
Silicon macOS installs with the bundled native runtime, native is the default
engine when no explicit override is set. Docker Compose stays the default on
Linux and Intel macOS.

## What it is

Hack needs something to run your services in. On Linux, Intel macOS, or when
Compose is pinned, that is Docker Compose, which needs a Docker app running on
your machine.

With the native backend, Hack runs admitted project workloads as containers in a
provider-managed Linux virtual machine. You do not need Docker Desktop or OrbStack
on the Mac. The pool runs its pinned Docker Engine inside the VM; it does not use
your host's Docker app. Preparing that provider pool is still a separate step.

It is not a different container format. Your images and your Compose file are the
same. Projects the pool was started with share its VM resources. A running pool refuses
a start from an unshared project root.

Your project stays the same. The `.hack/` folder, the commands (`hack up`,
`hack down`, `hack logs`) and your env and secrets are the same on both backends.

## What it is not

- **Backend selection.** Native is the default on Apple Silicon macOS installs
  that bundle the native runtime (falling back to Compose before startup for
  unsupported projects when Docker is reachable, and keeping already-running
  Compose projects on Compose across upgrade). Compose stays the default on
  Linux and Intel macOS. Pin Compose with `hack config set runtime.engine compose`
  (or `--global`), or override one command with `HACK_RUNTIME_BACKEND=compose`.
- **Not only in `hack-next`.** Standard Apple Silicon macOS installs bundle the
  native runtime; `hack-next` remains the separate prerelease channel with
  isolated homes.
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

For the Compose-file native frontend, the compiler prepares the workload plan and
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

The VM provider is a pinned third-party release today. Setup lists it, with its
hash and source, before it downloads anything; see [try it](try-it.md). Hack's
own VM launcher is planned to replace it.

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
- **Safe to try.** `hack-next` installs beside stable Hack with its own files. It
  does not edit your PATH, your stable `hack`, or `~/.hack`.

What you give up today:

- Following logs live as a verified native capability. `hack logs --follow` is
  available for testing; real-VM acceptance for authored and adopted projects
  is still pending.
- UDP ports.
- Automatic restart for services that publish a port.
- Setup-free first use. Run `hack native setup` once per installed version;
  interactive `hack up` can offer it.

Use Compose if you need any of these.

## Who should try it

Try it if you use an Apple Silicon Mac, you are comfortable testing beta software,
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

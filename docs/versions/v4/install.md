# Install

## Prerequisites

Use a machine with a supported Hack release binary and a running Docker-compatible engine with Docker Compose. macOS users can install through Homebrew. Local DNS and certificate trust setup can require native approval. Check the engine before project startup:

```sh
docker info
docker compose version
```

Homebrew and the `latest` release installer now install v5. To install v4,
download the v4 release installer, review it, and select the version explicitly:

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/download/v4.2.4/hack-install.sh \
  --output hack-install.sh
less hack-install.sh
HACK_INSTALL_TAG=v4.2.4 bash hack-install.sh
hack version
```

These docs describe v4.2.4. v4 release archives cover macOS (Apple Silicon and
Intel) and Linux x86_64, not Linux arm64. Verify the installed version before
following these docs.

Continue with [Getting started](getting-started.md).

## Set up local Compose routing

Before starting a Compose project on a new development host:

```sh
hack global install
```

Read the prompts. This configures shared local routing, DNS and certificate
trust and can require native approval. Confirm the Docker-compatible engine is
running. Do not expect a remote host's local names or trust to appear on your
laptop automatically. Follow the matching project guide if setup reports a
missing prerequisite. This documentation does not perform these host changes.

#!/bin/sh
# Codex setup script: runs with network access before the agent phase.
# Codex tasks have no Docker engine, so this sets up env-only use.
set -eu
# Hack v5 prerelease until 5.0 is stable; see the page for the stable line.
hack="$HOME/.hack-next/bin/hack-next"
if ! "$hack" --version >/dev/null 2>&1; then
  tmp=$(mktemp -d)
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
    --output "$tmp/hack-next-install.sh"
  sh "$tmp/hack-next-install.sh"
  rm -rf "$tmp"
fi
# Health check: the project env resolves (values stay hidden).
"$hack" env list --no-interactive >/dev/null && echo "hack: $("$hack" --version) ready for env commands"

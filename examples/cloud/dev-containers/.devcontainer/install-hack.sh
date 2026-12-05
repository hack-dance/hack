#!/bin/sh
# onCreateCommand: install Hack for the container user. No sudo.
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
# A wrapper in ~/.local/bin, which Ubuntu's login profile puts on PATH, so
# terminals can type hack-next. (A symlink does not work: the launcher finds
# its install from its own path.)
mkdir -p "$HOME/.local/bin"
printf '#!/bin/sh\nexec "$HOME/.hack-next/bin/hack-next" "$@"\n' > "$HOME/.local/bin/hack-next"
chmod 755 "$HOME/.local/bin/hack-next"
"$hack" --version

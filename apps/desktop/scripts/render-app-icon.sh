#!/usr/bin/env bash
# Regenerate the Hack mark assets from scripts/hack-mark.ts:
#   assets/brand/hack-mark.svg   one-colour mark (docs), copied to ui/assets for the app
#   assets/brand/app-icon-{dark,light}.svg   the Dock tiles
#   app/assets/app-icon-{dark,light}.png     1024 px Dock icons embedded by app/src/dock_icon.rs
# Needs bun and rsvg-convert (librsvg).
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
bun scripts/hack-mark.ts mark > assets/brand/hack-mark.svg
for mode in dark light; do
  bun scripts/hack-mark.ts "$mode" > "assets/brand/app-icon-$mode.svg"
  rsvg-convert -w 1024 -h 1024 "assets/brand/app-icon-$mode.svg" -o "app/assets/app-icon-$mode.png"
done
cp assets/brand/hack-mark.svg ui/assets/hack-mark.svg

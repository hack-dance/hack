#!/usr/bin/env bash
# Build input is scripts/build.sh --release on a native macOS runner.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
work=$(mktemp -d "$RUNNER_TEMP/desktop-macos.XXXXXX")
app="$work/image/Hack Desktop.app"
contents="$app/Contents"
binary="$contents/MacOS/hack-desktop"
iconset="$work/Hack.iconset"
out="$RUNNER_TEMP/desktop-assets"
stem="hack-desktop-$RELEASE_VERSION-darwin-$DESKTOP_ARCH"
mkdir -p "$contents/MacOS" "$contents/Resources" "$iconset" "$out"
install -m 755 target/release/hack-desktop "$binary"
test "$(lipo -archs "$binary")" = "$DESKTOP_ARCH"
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    pixels=$((size * scale))
    suffix=""
    if [[ $scale == 2 ]]; then suffix=@2x; fi
    sips -z "$pixels" "$pixels" app/assets/app-icon-dark.png \
      --out "$iconset/icon_${size}x${size}${suffix}.png" >/dev/null
  done
done
iconutil -c icns "$iconset" -o "$contents/Resources/Hack.icns"
cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIdentifier</key><string>dance.hack.desktop</string>
  <key>CFBundleName</key><string>Hack Desktop</string>
  <key>CFBundleExecutable</key><string>hack-desktop</string>
  <key>CFBundleIconFile</key><string>Hack.icns</string>
  <key>CFBundleShortVersionString</key><string>${RELEASE_VERSION%%-*}</string>
  <key>CFBundleVersion</key><string>$GITHUB_RUN_NUMBER</string>
  <key>HackReleaseVersion</key><string>$RELEASE_VERSION</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$contents/Info.plist"
cp target/ghostty-inputs/nerd-fonts-symbols-*/{LICENSE,README.md} "$contents/Resources/"
cp assets/licenses/LICENSE-GHOSTTY "$contents/Resources/"
cp ../../LICENSE "$contents/Resources/LICENSE-Hack"

# Import the CI identity into a run-local keychain. Restrict selection to the
# requested team's Developer ID Application identity in that keychain.
umask 077
keychain="$work/signing.keychain-db"
password=$(openssl rand -hex 32)
security create-keychain -p "$password" "$keychain"
trap 'security delete-keychain "$keychain"' EXIT
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
printf '%s' "$APPLE_CERTIFICATE_P12" | base64 -D > "$work/identity.p12"
security import "$work/identity.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
rm "$work/identity.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
identity=$(security find-identity -v -p codesigning "$keychain" | \
  awk -v team="($APPLE_TEAM_ID)\"" '/"Developer ID Application: / && $NF == team {print $2}')
[[ "$identity" =~ ^[[:xdigit:]]{40}$ ]]
sign=(--force --timestamp --sign "$identity" --keychain "$keychain")

notarize() {
  xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "$APPLE_ID_PASSWORD" \
    --team-id "$APPLE_TEAM_ID" --wait --timeout 30m --output-format json > "$work/notary.json"
  test "$(plutil -extract status raw "$work/notary.json")" = Accepted
  plutil -extract id raw "$work/notary.json"
}

codesign "${sign[@]}" --options runtime "$app"
ditto -c -k --keepParent "$app" "$work/app.zip"
notarize "$work/app.zip"
xcrun stapler staple "$app"
codesign --verify --deep --strict --verbose=2 "$app"
spctl --assess --type execute --verbose=2 "$app"
xcrun stapler validate "$app"
mkdir "$work/test-home"
HOME="$work/test-home" HACK_DAEMON_AUTOSTART_DISABLE=1 "$binary" --list-fixtures > "$work/fixtures"
grep -qx loading "$work/fixtures"
# ditto preserves the stapled bundle's extended attributes for direct download.
ditto -c -k --sequesterRsrc --keepParent "$app" "$out/$stem.zip"
ln -s /Applications "$work/image/Applications"
hdiutil create -fs HFS+ -format UDZO -volname 'Hack Desktop' -srcfolder "$work/image" "$out/$stem.dmg"
codesign "${sign[@]}" "$out/$stem.dmg"
notarize "$out/$stem.dmg"
xcrun stapler staple "$out/$stem.dmg"
codesign --verify --strict --verbose=2 "$out/$stem.dmg"
spctl --assess --type open --context context:primary-signature --verbose=2 "$out/$stem.dmg"
xcrun stapler validate "$out/$stem.dmg"

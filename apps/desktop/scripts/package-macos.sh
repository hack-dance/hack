#!/usr/bin/env bash
# Sign the files staged by the native macOS build on a fresh runner.
set -euo pipefail
inputs="$RUNNER_TEMP/sign-inputs"
work=$(mktemp -d "$RUNNER_TEMP/desktop-macos.XXXXXX")
app="$work/image/Hack Desktop.app"
contents="$app/Contents"
binary="$contents/MacOS/hack-desktop"
iconset="$work/Hack.iconset"
out="$RUNNER_TEMP/desktop-assets"
stem="hack-desktop-$RELEASE_VERSION-darwin-$DESKTOP_ARCH"
mkdir -p "$contents/MacOS" "$contents/Resources" "$iconset" "$out"
install -m 755 "$inputs/hack-desktop" "$binary"
test "$(lipo -archs "$binary")" = "$DESKTOP_ARCH"
for size in 16 32 128 256 512; do
  for scale in 1 2; do
    pixels=$((size * scale))
    suffix=""
    if [[ $scale == 2 ]]; then suffix=@2x; fi
    sips -z "$pixels" "$pixels" "$inputs/app-icon-dark.png" \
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
cp "$inputs"/{LICENSE,README.md,LICENSE-GHOSTTY,LICENSE-Hack} "$contents/Resources/"

# Embed the native menu bar helper inside Contents/Library/LoginItems so
# SMAppService and `hack desktop --menubar` resolve it cleanly from the signed app.
menubar_app="$contents/Library/LoginItems/HackMenuBar.app"
menubar_contents="$menubar_app/Contents"
menubar_binary="$menubar_contents/MacOS/hack-menubar"
mkdir -p "$menubar_contents/MacOS"
install -m 755 "$inputs/hack-menubar" "$menubar_binary"
test "$(lipo -archs "$menubar_binary")" = "$DESKTOP_ARCH"
cat > "$menubar_contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIdentifier</key><string>dance.hack.menubar</string>
  <key>CFBundleName</key><string>Hack Menu Bar</string>
  <key>CFBundleDisplayName</key><string>Hack Menu Bar</string>
  <key>CFBundleExecutable</key><string>hack-menubar</string>
  <key>CFBundleShortVersionString</key><string>${RELEASE_VERSION%%-*}</string>
  <key>CFBundleVersion</key><string>$GITHUB_RUN_NUMBER</string>
  <key>HackReleaseVersion</key><string>$RELEASE_VERSION</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$menubar_contents/Info.plist"

# Import the CI identity into a run-local keychain. Restrict selection to the
# requested team's Developer ID Application identity in that keychain. The
# export can hold more than one valid identity for the team (a renewed
# certificate beside the old one); take the first.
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
  awk -v team="($APPLE_TEAM_ID)\"" '!selected && /"Developer ID Application: / && $NF == team {print $2; selected = 1}')
# An explicit exit: the macOS runners run this under the system bash 3.2, where
# a failed [[ ]] on its own line does not stop a `set -e` script.
if ! [[ "$identity" =~ ^[[:xdigit:]]{40}$ ]]; then
  echo "No valid Developer ID Application identity for the requested team" >&2
  exit 1
fi
sign=(--force --timestamp --sign "$identity" --keychain "$keychain")

notarize() {
  xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "$APPLE_ID_PASSWORD" \
    --team-id "$APPLE_TEAM_ID" --wait --timeout 30m --output-format json > "$work/notary.json"
  test "$(plutil -extract status raw "$work/notary.json")" = Accepted
  plutil -extract id raw "$work/notary.json"
}

codesign "${sign[@]}" --options runtime "$menubar_app"
codesign "${sign[@]}" --options runtime "$app"
ditto -c -k --keepParent "$app" "$work/app.zip"
notarize "$work/app.zip"
xcrun stapler staple "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign --verify --strict --verbose=2 "$menubar_app"
spctl --assess --type execute --verbose=2 "$app"
xcrun stapler validate "$app"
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

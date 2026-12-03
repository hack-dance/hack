#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
desktop=$PWD
work=$(mktemp -d "$RUNNER_TEMP/desktop-linux.XXXXXX")
out="$RUNNER_TEMP/desktop-assets"
stem="hack-desktop-$RELEASE_VERSION-linux-$DESKTOP_ARCH"
root="$work/package"
case "$(dpkg --print-architecture):$DESKTOP_ARCH" in
  amd64:x86_64|arm64:arm64) ;;
  *) echo "Unexpected Linux package architecture" >&2; exit 1 ;;
esac
mkdir -p "$root/usr/bin" "$root/usr/share/applications" \
  "$root/usr/share/icons/hicolor/1024x1024/apps" "$root/usr/share/doc/hack-desktop" "$out"
install -m 755 target/release/hack-desktop "$root/usr/bin/"
install -m 644 app/assets/app-icon-dark.png "$root/usr/share/icons/hicolor/1024x1024/apps/hack-desktop.png"
cat > "$root/usr/share/applications/dance.hack.desktop.desktop" <<'ENTRY'
[Desktop Entry]
Type=Application
Name=Hack Desktop
Exec=hack-desktop
Icon=hack-desktop
Terminal=false
Categories=Development;
ENTRY
cp "$desktop"/target/ghostty-inputs/nerd-fonts-symbols-*/{LICENSE,README.md} "$root/usr/share/doc/hack-desktop/"
cp assets/licenses/LICENSE-GHOSTTY "$root/usr/share/doc/hack-desktop/"
cp ../../LICENSE "$root/usr/share/doc/hack-desktop/copyright"
tar -C "$root/usr" -czf "$out/$stem.tar.gz" bin share

# Derive the shared-library dependencies from the executable on its build
# architecture. GPUI also loads the graphics/display drivers at runtime.
cd "$work"
mkdir -p debian "$root/DEBIAN"
cat > debian/control <<'CONTROL'
Source: hack-desktop
Section: devel
Priority: optional
Maintainer: Hack <maintainers@users.noreply.github.com>

Package: hack-desktop
Architecture: any
Description: Native desktop interface for the Hack CLI
CONTROL
deps=$(dpkg-shlibdeps -O -e"$root/usr/bin/hack-desktop")
cat > "$root/DEBIAN/control" <<CONTROL
Package: hack-desktop
Version: ${RELEASE_VERSION/-/\~}
Section: devel
Priority: optional
Architecture: $(dpkg --print-architecture)
Maintainer: Hack <maintainers@users.noreply.github.com>
Depends: ${deps#shlibs:Depends=}, libvulkan1, libwayland-client0, libxkbcommon-x11-0
Recommends: mesa-vulkan-drivers
Description: Native desktop interface for the Hack CLI
CONTROL
dpkg-deb --root-owner-group --build "$root" "$out/$stem.deb"
mkdir test-home extracted
export HOME="$work/test-home" HACK_DAEMON_AUTOSTART_DISABLE=1
for format in tar deb; do
  if [[ $format == tar ]]; then
    tar -C extracted -xzf "$out/$stem.tar.gz"
    exe=extracted/bin/hack-desktop
  else
    dpkg-deb -x "$out/$stem.deb" extracted
    exe=extracted/usr/bin/hack-desktop
  fi
  "$exe" --list-fixtures > fixtures
  grep -qx loading fixtures
done

#!/usr/bin/env bash
# Produce the ARM64 firmware input for Apple Clang on Ubuntu 24.04 x86_64.
# Run from the checkout or an unpacked native source archive. No system installs.
set -euo pipefail
umask 077
export LC_ALL=C
recipe=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
[[ $# = 1 && ! -e $1 && ! -L $1 ]] || { echo 'Expected one new output directory' >&2; exit 2; }
[[ $(uname -sm) = 'Linux x86_64' ]] || { echo 'Use an Ubuntu 24.04 x86_64 builder' >&2; exit 2; }
jobs=${FIRMWARE_JOBS:-4}
[[ $jobs =~ ^[1-9][0-9]?$ ]] || { echo 'Invalid FIRMWARE_JOBS' >&2; exit 2; }
work=$(mktemp -d "${TMPDIR:-/tmp}/hack-firmware.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
work=$(cd "$work" && pwd -P)
[[ $work != *[[:space:]]* ]] || { echo 'Use a scratch directory without spaces' >&2; exit 2; }

check() {
  printf '%s  %s\n' "$1" "$2" | sha256sum -c --status - || { echo "Unexpected SHA-256 for ${2##*/}" >&2; exit 1; }
}
fetch() {
  curl -qfsSL --proto '=https' --proto-redir '=https' --connect-timeout 15 \
    --retry 3 --max-time 240 --max-filesize 268435456 --output "$work/input" "$1"
  check "$2" "$work/input"
}
source_tar() {
  local pin file url
  read -r pin file url < <(awk -v file="$1" '$2 == file {print $1,$2,$3}' "$recipe/../native-sources.lock")
  [[ $file = "$1" && $pin = "$2" && $url = https://* ]]
  if [[ -f $recipe/../$file ]]; then
    check "$pin" "$recipe/../$file"
    cp "$recipe/../$file" "$work/$file"
  else
    fetch "$url" "$pin"
    mv "$work/input" "$work/$file"
  fi
}

# Unpack exact Noble packages as a non-root user. Do not execute maintainer scripts.
mkdir "$work"/{tools,bin,tmp,home,fw} "$work/bin/lib"
check 206c1b5a9ce3c12db3af32f33f0b2123eb2f358ed3a52a10991eef25eef502cc "$recipe/tools.lock"
while read -r pin package; do
  fetch "https://archive.ubuntu.com/ubuntu/$package" "$pin"
  dpkg-deb -x "$work/input" "$work/tools"
done < "$recipe/tools.lock"
source_tar libkrunfw.tar.gz 4bb6bec8e8d5b398e07f3ac6355b33db829645c26c089aae1a78fdd88c5eddf6
source_tar linux-6.18.60.tar.xz 3c2f44ef6acc021a7ad444d9a2e6ec1ef488ff09368793d0004a6080f69d621e

# Use the extracted headers and toolchain with the builder's runtime libraries.
I="$work/tools/usr"
printf 'GROUP ( /lib/x86_64-linux-gnu/libc.so.6 %s/lib/x86_64-linux-gnu/libc_nonshared.a AS_NEEDED ( /lib64/ld-linux-x86-64.so.2 ) )\n' "$I" > "$work/bin/lib/libc.so"
for lib in crypto.so.3 ssl.so.3 z.so.1 elf.so.1; do
  ln -s "/lib/x86_64-linux-gnu/lib$lib" "$work/bin/lib/lib${lib%.*}"
done
cat > "$work/bin/cc" <<'CC'
#!/bin/sh
exec "$I/bin/x86_64-linux-gnu-gcc-11" -B"$I/bin/" -B"$I/lib/x86_64-linux-gnu/" \
  -isystem "$I/include/x86_64-linux-gnu" -isystem "$I/include" \
  -L"$work/bin/lib" -L"$I/lib/x86_64-linux-gnu" "$@"
CC
chmod 700 "$work/bin/cc"
ln -s cc "$work/bin/gcc"
ln -s "$I/bin/aarch64-linux-gnu-gcc-11" "$work/bin/aarch64-linux-gnu-gcc"
build() {
  env -i LC_ALL=C LANG=C TZ=UTC HOME="$work/home" TMPDIR="$work/tmp" work="$work" I="$I" \
    PATH="$work/bin:$I/bin:/usr/bin:/bin" BISON_PKGDATADIR="$I/share/bison" M4="$I/bin/m4" \
    LD_LIBRARY_PATH="$I/lib/x86_64-linux-gnu:$I/lib" ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- \
    PKG_CONFIG_LIBDIR="$I/lib/x86_64-linux-gnu/pkgconfig:$I/share/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$work/tools" \
    PYTHONPATH="$I/lib/python3/dist-packages" PYTHONDONTWRITEBYTECODE=1 \
    CCACHE_DISABLE=1 XZ_DEFAULTS=-T1 KBUILD_BUILD_USER=root KBUILD_BUILD_HOST=libkrunfw \
    KBUILD_BUILD_TIMESTAMP='Mon Jun  1 16:28:39 CEST 2026' "$@"
}
(
  cd "$work/fw"
  tar --no-same-owner --no-same-permissions -xzf ../libkrunfw.tar.gz --strip-components=1
  # Resolve pyelftools from the extracted package before the long kernel build.
  build python3 -PS bin2cbundle.py --help > /dev/null
  tar --no-same-owner --no-same-permissions -xJf ../linux-6.18.60.tar.xz
  find patches/ -name '0*.patch' | sort > series
  xargs -d '\n' sha256sum < series > patches.sha256
  check cd6732626c7761879f9610d3cce06cd082ebc279048334970730a6e097d4ba14 patches.sha256
  while read -r patchfile; do
    patch --batch --forward --silent -p1 -d linux-6.18.60 < "$patchfile"
  done < series
  cp config-libkrunfw_aarch64 linux-6.18.60/.config
  build make -s -C linux-6.18.60 -j"$jobs" olddefconfig
  check 30b5a9433e54fd7aaa4fb06948bee4fbb886fdfdda52f212317022cb4f15e7b0 linux-6.18.60/.config
  build make -s -C linux-6.18.60 -j"$jobs" Image
  image=linux-6.18.60/arch/arm64/boot/Image
  check fc49b408f8049c62ca7d680cda1cdabfff5136d38d817465a0594d47573704d7 "$image"
  build python3 -PS bin2cbundle.py --os Darwin -t Image "$image" kernel.c
  check 55621c47bd15e0738239aff0c22013cf4d9bc2b5079303e893166ef83223d835 kernel.c
)
mkdir -- "$1"
cp "$work/fw/linux-6.18.60/.config" "$1/kernel.config"
cp "$work/fw/kernel.c" "$1/kernel.c"

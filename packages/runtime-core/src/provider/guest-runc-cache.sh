# Cache pinned executables in guest memory, independent of host-share ownership.
# Interrupted setup is retained for VM teardown; never reuse or repair it in place.
set -eu
test "$#" = 4
for digest in "$3" "$4"; do
 test "${#digest}" = 64
 case "$digest" in *[!0-9a-f]*) exit 64;; esac
done
test "$(cat /storage/.hack-local-owner)" = "$1"
test "$(cat /proc/sys/kernel/random/boot_id)" = "$2"
test "$(findmnt -n -o FSTYPE --mountpoint /opt/hack-engine)" = virtiofs
test "$(findmnt -n -o FSTYPE --mountpoint /run/hack-local)" = tmpfs
test "$(stat -c %u:%g:%a /run/hack-local)" = 0:0:700
total=0
for name in runc docker-init; do
 path=/opt/hack-engine/$name
 test -f "$path"
 test ! -L "$path"
 size=$(stat -c %s "$path")
 test "$size" -gt 0
 test "$size" -le 33554432
 total=$((total + size))
 if mountpoint -q "$path"; then exit 44; fi
done
test "$total" -le 33554432
cache=/run/hack-local/engine-exec
test ! -e "$cache"
test ! -L "$cache"
mkdir -m 700 "$cache"
mount -t tmpfs -o size=32m,mode=700,nosuid,nodev tmpfs "$cache"
# One read of each executable over the host share, by the copy. A copy that fails to read
# or to write ends the script at that line, and the file it leaves is not executable. The
# digest is then taken of the cache's own copy, so it is of what the cache holds, before
# that copy is made executable. It is hashed again below, at the path it is executed from.
for name in runc docker-init; do
 case "$name" in runc) expected=$3;; docker-init) expected=$4;; esac
 cat "/opt/hack-engine/$name" > "$cache/$name"
 test "$(sha256sum "$cache/$name" | cut -d ' ' -f 1)" = "$expected"
 chmod 555 "$cache/$name"
 test "$(stat -c %u:%g:%a "$cache/$name")" = 0:0:555
done
mount -o remount,ro "$cache"
for name in runc docker-init; do
 path=/opt/hack-engine/$name
 # Release the original read-only share's cached pages before the verified
 # tmpfs copy hides it. Advice is optional and never targets the copy.
 /usr/bin/fadvise -a dontneed "$path" >/dev/null 2>&1 || :
 mount --bind "$cache/$name" "$path"
 mount -o remount,bind,ro "$path"
 test "$(findmnt -n -o FSTYPE --mountpoint "$path")" = tmpfs
 test "$(stat -c %u:%g:%a "$path")" = 0:0:555
 case "$name" in runc) expected=$3;; docker-init) expected=$4;; esac
 test "$(sha256sum "$path" | cut -d ' ' -f 1)" = "$expected"
done
for target in "$cache" /opt/hack-engine/runc /opt/hack-engine/docker-init; do
 case ",$(findmnt -n -o OPTIONS --mountpoint "$target")," in *,ro,*) ;; *) exit 45;; esac
done
printf 'engine-exec-cache-v1\n'

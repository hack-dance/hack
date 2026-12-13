set -efu
umask 077
transport=${11:-raw}
case "$transport" in raw|reservation-v1) :;; *) exit 1;; esac
action=$1; allocation=$2; marker=$3; socket=$4; digest=$5; target=$6; ticks=$7; port=$8
test "$(findmnt -n -o FSTYPE --target /run/hack-local)" = tmpfs
base=/run/hack-local/graph-relays
bin_dir=/run/hack-local/bin
cached="$bin_dir/stream-relay-$digest"
root="$base/$allocation"
private_dir() { test ! -L "$1" && test -d "$1" && test "$(stat -c %u:%g:%a "$1")" = 0:0:700; }
private_file() {
 test ! -L "$1"; test -f "$1"; test "$(stat -c %u:%g:%a:%h "$1")" = 0:0:600:1
 test "$(stat -c %s "$1")" -le 256
}
start_ticks() { sed 's/.*) //' "/proc/$1/stat" | awk '{print $20}'; }
cached_binary() {
 private_dir "$bin_dir" &&
 test ! -L "$cached" && test -f "$cached" && test -x "$cached" &&
 test "$(stat -c %u:%g:%a:%h "$cached")" = 0:0:500:1 &&
 test "$(sha256sum "$cached" | cut -d' ' -f1)" = "$digest"
}
stage_cached_binary() {
 if test -e "$cached" || test -L "$cached"; then
  cached_binary || return 1
  cat >/dev/null
  return 0
 fi
 test ! -L "$bin_dir"
 test -e "$bin_dir" || mkdir -m 700 "$bin_dir" 2>/dev/null || test -d "$bin_dir"
 private_dir "$bin_dir"
 test ! -L "$cached"
 tmp="$bin_dir/stream-relay-$digest.tmp.$$"
 if ! { base64 -d | gzip -d > "$tmp"; } || test "$(sha256sum "$tmp" | cut -d' ' -f1)" != "$digest"; then
  rm -f "$tmp"
  return 1
 fi
 chmod 500 "$tmp"
 mv -f "$tmp" "$cached"
 cached_binary
}
check_binary() {
 test ! -L "$root/relay"; test -f "$root/relay"
 test "$(stat -c %u:%g:%a:%h "$root/relay")" = 0:0:500:1
 test "$(sha256sum "$root/relay" | cut -d' ' -f1)" = "$digest"
}
check_socket() {
 private_file "$root/socket"
 test ! -L "$socket"; test -S "$socket"
 test "$(stat -c %u:%g:%a:%h "$socket")" = 0:0:700:1
 test "$(stat -c %d:%i "$socket")" = "$(cat "$root/socket")"
}
read_process() {
 private_file "$root/process"
 set -- $(cat "$root/process")
 test "$#" = 2
 case "$1:$2" in *[!0-9:]*|:*|*:) return 1;; esac
 pid=$1; born=$2; test "$pid" -gt 1; test "$born" -gt 0
}
alive() {
 test -e "/proc/$pid/stat" || return 1
 test "$(start_ticks "$pid")" = "$born" || return 1
 test "$(sed 's/.*) //' "/proc/$pid/stat" | cut -d' ' -f1)" != Z
}
# Only the pre-fork fence can authorize retirement of incomplete executable bytes.
check_staging() {
 test ! -e "$socket"; test ! -L "$socket"
 if test ! -e "$root" && test ! -L "$root"; then return; fi
 private_dir "$base"; private_dir "$root"
 private_file "$root/owner"; test "$(cat "$root/owner")" = "$marker"
 expected=1
 for name in relay relay.pending; do
  file="$root/$name"
  if test -e "$file" || test -L "$file"; then
   test ! -L "$file"; test -f "$file"
   case "$(stat -c %u:%g:%a:%h "$file")" in 0:0:600:1|0:0:500:1) :;; *) return 1;; esac
   test "$(stat -c %s "$file")" -le 262144
   expected=$((expected+1))
  fi
 done
 # Includes dotfiles and unexpected process/socket receipts; never recursively delete them.
 test "$(find "$root" -mindepth 1 -maxdepth 1 | wc -l)" -eq "$expected"
}
if test "$action" = start-cached; then
 if test ! -e "$cached" && test ! -L "$cached"; then
  printf 'need-binary\n'; exit 0
 fi
 action=start
fi
# RELAY_FENCE
if test "$action" = start; then
 test ! -L "$base"
 # Concurrent starts of other slots may create it first; private_dir decides.
 test -e "$base" || mkdir -m 700 "$base" 2>/dev/null || test -d "$base"
 private_dir "$base"
 # The compact listener lives on its own boot-local mount.
 case "$socket" in
  /run/hb/*)
   test "$socket" = "/run/hb/$(printf '%02d' "$slot")"
   private_dir /run/hb
   test "$(findmnt -n -o FSTYPE --mountpoint /run/hb)" = tmpfs
   ;;
 esac
 test ! -L "$socket"; test ! -e "$socket"
 mkdir -m 700 "$root"
 printf '%s\n' "$marker" > "$root/owner"
 stage_cached_binary
 cat "$cached" > "$root/relay.pending"
 chmod 500 "$root/relay.pending"
 mv "$root/relay.pending" "$root/relay"
 check_binary
 if test "$serial" -ne 0; then fence_write launching; fi
 # This shell records its own PID before exec: no detached child can start after recorded exit.
 /bin/sh -c '
 set -eu; umask 077; set -C
 printf "%s %s\n" "$$" "$(sed "s/.*) //" /proc/$$/stat | awk "{print \$20}")" > "$1/process"
 if test "$6" = reservation-v1; then
  exec "$1/relay" "$2" 127.0.0.1 "$3" 10000 --netns "$4" "$5" --reservation "$7"
 fi
 exec "$1/relay" "$2" 127.0.0.1 "$3" 10000 --netns "$4" "$5"
 ' relay-child "$root" "$socket" "$port" "$target" "$ticks" "$transport" "$allocation" </dev/null >/dev/null 2>&1 &
 # Same 5 s bound (25 * 2 ms + 495 * 10 ms), probing quickly while the relay binds.
 i=0
 while test "$i" -lt 520; do
  if test -S "$socket" && test -f "$root/process"; then break; fi
  if test "$i" -lt 25; then sleep .002; else sleep .01; fi
  i=$((i + 1))
 done
 read_process
 alive
 test "$(stat -Lc %d:%i /proc/$pid/exe)" = "$(stat -c %d:%i "$root/relay")"
 test -S "$socket"; test ! -L "$socket"
 stat -c %d:%i "$socket" > "$root/socket"
 check_socket
 printf 'running\n'
 exit
fi
if test "$action" = remove && test ! -e "$root" && test ! -L "$root"; then
 printf 'removed\n'; exit
fi
private_dir "$base"; private_dir "$root"
if test "$action" = remove && test "$serial" -ne 0 &&
   { test "$phase" = stopped || test "$phase" = discarded; } &&
   test ! -e "$root/owner" && test ! -L "$root/owner"; then
 # The owner marker is removed last. Under the exact terminal slot fence,
 # resume an interrupted rmdir only if the allocation is empty.
 test ! -e "$socket"; test ! -L "$socket"
 rmdir "$root"
 printf 'removed\n'; exit
fi
private_file "$root/owner"; test "$(cat "$root/owner")" = "$marker"
if test "$action" = remove && test "$serial" -ne 0 && test "$phase" = discarded; then
 check_staging
 for name in relay.pending relay; do
  if test -e "$root/$name"; then rm "$root/$name"; fi
 done
 rm "$root/owner"; rmdir "$root"
 printf 'removed\n'; exit
fi
if test "$action" = remove; then
 # Called only after the host has durably committed confirmed process exit.
 for file in process socket; do
  if test -e "$root/$file" || test -L "$root/$file"; then private_file "$root/$file"; rm "$root/$file"; fi
 done
 if test -e "$root/relay" || test -L "$root/relay"; then check_binary; rm "$root/relay"; fi
 rm "$root/owner"
 rmdir "$root"
 printf 'removed\n'; exit
fi
check_binary
read_process
if test "$action" = inspect-retirement && test -e "/proc/$pid/stat"; then
 # A reused PID is not proof that the recorded helper exited safely.
 test "$(start_ticks "$pid")" = "$born"
fi
if alive; then
 test "$(stat -Lc %d:%i /proc/$pid/exe)" = "$(stat -c %d:%i "$root/relay")"
 if test "$action" = inspect || test "$action" = inspect-retirement; then check_socket; printf 'running\n'; exit; fi
 test "$action" = stop
 "$root/relay" --stop "$pid" "$born"
 ! alive
elif test "$action" = inspect || test "$action" = inspect-retirement; then
 printf 'exited\n'; exit
fi
test "$action" = stop
if test -e "$socket" || test -L "$socket"; then check_socket; rm "$socket"; fi
if test "$serial" -ne 0; then fence_write stopped; fi
printf 'stopped\n'

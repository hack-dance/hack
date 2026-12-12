test "$action" = capture
stage=6
# No authority to retire. The caller must inspect the allocation.
inspect_retirement() { printf 'relay-needs-inspection-v1\n'; exit 0; }
case "$phase" in
 launching) :;;
 preparing|discarding|discarded|cancelled|closing|stopped) inspect_retirement;;
 *) exit 1;;
esac
stage=7
private_dir "$base"; private_dir "$root"
private_file "$root/owner"; test "$(cat "$root/owner")" = "$marker"
stage=8
test ! -L "$root/relay"; test -f "$root/relay"
test "$(stat -c %u:%g:%a:%h "$root/relay")" = 0:0:500:1
checksum=$(sha256sum "$root/relay")
test "${checksum%% *}" = "$digest"
stage=9
private_file "$root/process"
set -- $(cat "$root/process")
test "$#" = 2; pid=$1; born=$2; number "$pid"; number "$born"; test "$pid" -gt 1
printf '%s %s\n' "$pid" "$born" | cmp -s - "$root/process"
stage=10
test -e "/proc/$pid" || inspect_retirement
test -r "/proc/$pid/stat"
# Read state and birth tick together. A reused PID must never request retirement.
fields=$(sed 's/.*) //' "/proc/$pid/stat")
set -- $fields
test "$#" -ge 20; test "${20}" = "$born"
if test "$1" = Z; then inspect_retirement; fi
stage=11
executable=$(stat -c %d:%i "$root/relay")
test "$(stat -Lc %d:%i "/proc/$pid/exe")" = "$executable"
stage=12
private_file "$root/socket"
test ! -L "$socket"; test -S "$socket"
set -- $(stat -c '%u:%g:%a:%h %d:%i' "$socket")
test "$#" = 2; test "$1" = 0:0:700:1; socket_identity=$2
test "$socket_identity" = "$(cat "$root/socket")"
# The kernel socket inode is distinct from the filesystem socket inode.
# The helper enters the target network namespace before creating its listener.
stage=13
kernel=$(awk -v path="$socket" '$8 == path { print $7 }' "/proc/$pid/net/unix")
number "$kernel"
stage=14
found=0
set +f
for fd in /proc/"$pid"/fd/*; do
 if test "$(readlink "$fd")" = "socket:[$kernel]"; then found=1; break; fi
done
set -f
test "$found" = 1
printf 'relay-captured-v1 %s %s %s %s %s\n' "$pid" "$born" "$executable" "$socket_identity" "$kernel"

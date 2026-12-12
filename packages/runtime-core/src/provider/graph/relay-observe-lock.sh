# Read-only observation. Never invoke relay.sh or create/promote a fence here.
set -efu
stage=1
trap 'status=$?; if test "$status" -ne 0; then printf "relay-observation-refused %s\n" "$stage"; exit 0; fi' 0
exec 2>/dev/null
action=$1; allocation=$2; marker=$3; socket=$4; digest=$5; serial=$6; slot=$7
observed_pid=${8:-0}; observed_born=${9:-0}; observed_kernel=${10:-0}
base=/run/hack-local/graph-relays
root="$base/$allocation"
controls=/run/hack-local/relay-slots
control="$controls/slot-$slot"
private_dir() { test ! -L "$1" && test -d "$1" && test "$(stat -c %u:%g:%a "$1")" = 0:0:700; }
private_file() {
 test ! -L "$1"; test -f "$1"
 set -- $(stat -c '%u:%g:%a:%h %s' "$1")
 test "$#" = 2; test "$1" = 0:0:600:1; test "$2" -le 256
}
number() { case "$1" in ''|*[!0-9]*) return 1;; esac; test "$1" -gt 0; }
stage=2
private_dir /run/hack-local
test "$(findmnt -n -o FSTYPE --target /run/hack-local)" = tmpfs
stage=3
private_dir "$controls"; private_dir "$control"
private_file "$control/lock"
control_identity=$(stat -c %d:%i "$control")
lock_identity=$(stat -c %d:%i "$control/lock")
# Open only an existing descriptor. All relay writers take this lock exclusively.
stage=4
exec 9< "$control/lock"
flock -s -w 5 9
test "$(stat -c %d:%i "$control")" = "$control_identity"
test "$(stat -Lc %d:%i /proc/$$/fd/9)" = "$lock_identity"
test "$(stat -c %d:%i "$control/lock")" = "$lock_identity"
stage=5
test ! -e "$control/pending"; test ! -L "$control/pending"
private_file "$control/state"
fields=$(cat "$control/state")
set -- $fields
test "$#" = 3; test "$1" = "$serial"; test "$2" = "$allocation"
phase=$3
printf '%s %s %s\n' "$serial" "$allocation" "$phase" | cmp -s - "$control/state"
